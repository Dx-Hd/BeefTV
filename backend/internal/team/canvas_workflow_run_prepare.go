package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"reflect"
	"strings"
	"unicode"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type TeamWorkflowStart struct {
	CanvasID          string `json:"canvasId"`
	InstanceID        string `json:"instanceId"`
	CanvasRevision    int64  `json:"canvasRevision"`
	TemplateRevision  int    `json:"templateRevision"`
	ClientOperationID string `json:"clientOperationId"`
}

func workflowDigest(value any) (string, error) {
	encoded, err := json.Marshal(value)
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:]), nil
}

func workflowIdentifier(value string, limit int) bool {
	return value != "" && value == strings.TrimSpace(value) && len(value) <= limit && strings.IndexFunc(value, unicode.IsControl) < 0
}

func teamWorkflowImage(definition cw.Definition) (cw.Node, error) {
	if _, err := cw.Validate(definition); err != nil {
		return cw.Node{}, cw.BadRequest(err.Error())
	}
	if len(definition.Nodes) != 1 || len(definition.Edges) != 0 || len(definition.OutputNodeIDs) != 1 {
		return cw.Node{}, cw.BadRequest("团队运行目前只支持无输入的单图片生成步骤")
	}
	node := definition.Nodes[0]
	if definition.OutputNodeIDs[0] != node.ID {
		return cw.Node{}, cw.BadRequest("团队运行目前只支持无输入的单图片生成步骤")
	}
	if err := validateTeamWorkflowImageNode(node); err != nil {
		return cw.Node{}, err
	}
	return node, nil
}

func validateTeamWorkflowImageNode(node cw.Node, boundPrompt ...bool) error {
	if node.Role != "operation" || node.OperationID != "generate.image" || node.OperationVersion != 1 || node.MediaType != "image" || node.SourceTaskID != "" || node.VideoDurationSourceNodeID != "" || node.ResourceID != "" || node.Text != "" {
		return cw.BadRequest("团队运行目前只支持线性图片生成步骤")
	}
	for key := range node.Config {
		switch key {
		case "modelOption", "prompt", "size", "quality":
		default:
			return cw.BadRequest("该图片参数暂不支持团队工作流运行")
		}
	}
	textBound := len(boundPrompt) == 1 && boundPrompt[0]
	for _, key := range []string{"modelOption", "prompt", "size", "quality"} {
		value, ok := node.Config[key].(string)
		if key == "prompt" && textBound && (ok || node.Config[key] == nil) {
			continue
		}
		if !ok || strings.TrimSpace(value) == "" {
			return cw.BadRequest("图片模型、提示词、尺寸和质量均须明确设置")
		}
	}
	if !textBound {
		prompt, _ := node.Config["prompt"].(string)
		return validateTeamWorkflowPrompt(prompt)
	}
	return nil
}

func (s *CanvasWorkspace) StartTeamWorkflowRun(token, templateID string, request TeamWorkflowStart) (TeamWorkflowRun, error) {
	var result TeamWorkflowRun
	if !workflowIdentifier(templateID, 36) || !workflowIdentifier(request.CanvasID, 80) || !workflowIdentifier(request.InstanceID, 80) || !workflowIdentifier(request.ClientOperationID, 128) || request.CanvasRevision < 1 || request.TemplateRevision < 1 {
		return result, ErrInvalid
	}
	hash, err := workflowDigest(struct {
		TemplateID string
		Request    TeamWorkflowStart
	}{templateID, request})
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var previous model.TeamCanvasWorkflowRun
		err := tx.Where("team_id = ? AND member_id = ? AND client_operation_id = ?", member.TeamID, member.ID, request.ClientOperationID).First(&previous).Error
		if err == nil {
			if previous.RequestHash != hash {
				return ErrPointOperationConflict
			}
			if isTeamWorkflowChain(previous) {
				result, err = workflowChainView(tx, previous)
				return err
			}
			result = teamWorkflowRunView(previous)
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", request.CanvasID, member.TeamID, request.CanvasRevision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		var active int64
		if err := tx.Model(&model.TeamCanvasWorkflowRun{}).Where("team_id = ? AND canvas_id = ? AND instance_id = ? AND status IN ?", member.TeamID, request.CanvasID, request.InstanceID, []string{"waiting_confirmation", "waiting_next", "submitting", "running"}).Count(&active).Error; err != nil {
			return err
		}
		if active != 0 {
			return cw.BadRequest("该工作流已有未完成的运行，请先核对原操作")
		}
		template, err := teamWorkflowRow(tx, member.TeamID, templateID, request.TemplateRevision)
		if err != nil {
			return err
		}
		var definition cw.Definition
		if err := json.Unmarshal([]byte(template.DefinitionJSON), &definition); err != nil {
			return err
		}
		node, textInput, textWorkflow, err := teamWorkflowTextImage(definition)
		if err != nil {
			return err
		}
		if !textWorkflow {
			if len(definition.Nodes) > 1 {
				result, err = s.startTeamWorkflowChain(tx, member, request, template, definition, hash)
				return err
			}
			node, err = teamWorkflowImage(definition)
			if err != nil {
				return err
			}
		}
		service := s.canvas.WithRepository(repository.New(tx))
		raw, err := service.UserCanvasProject(member.TeamID, request.CanvasID)
		if err != nil {
			return err
		}
		var doc struct {
			Nodes       []map[string]any `json:"nodes"`
			Connections []map[string]any `json:"connections"`
		}
		decoder := json.NewDecoder(bytes.NewReader(raw))
		decoder.UseNumber()
		if err := decoder.Decode(&doc); err != nil {
			return err
		}
		var control, slot, textSlot map[string]any
		ids := map[string]bool{}
		for _, item := range doc.Nodes {
			id, _ := item["id"].(string)
			if id == "" || ids[id] {
				return cw.BadRequest("画布节点重复或缺失，请重新添加工作流")
			}
			ids[id] = true
			if id == request.InstanceID {
				control = item
			}
			metadata, _ := item["metadata"].(map[string]any)
			binding, _ := metadata["workflowSlot"].(map[string]any)
			if binding["instanceId"] == request.InstanceID {
				switch {
				case binding["nodeId"] == node.ID && slot == nil:
					slot = item
				case textWorkflow && binding["nodeId"] == textInput.ID && textSlot == nil:
					textSlot = item
				default:
					return cw.BadRequest("工作流槽位重复或不匹配，请重新添加工作流")
				}
			}
		}
		if control == nil || slot == nil || control["type"] != "workflow-control" || slot["type"] != "image" {
			return cw.BadRequest("工作流实例或图片槽位不存在")
		}
		controlParent, _ := control["parentId"].(string)
		slotParent, _ := slot["parentId"].(string)
		if controlParent == "" || controlParent != slotParent {
			return cw.BadRequest("工作流实例或图片槽位不存在")
		}
		frameFound := false
		for _, item := range doc.Nodes {
			if item["id"] == controlParent && item["type"] == "reusable-workflow" {
				frameFound = true
			}
		}
		if !frameFound {
			return cw.BadRequest("工作流容器不存在，请重新添加工作流")
		}
		metadata, _ := control["metadata"].(map[string]any)
		state, _ := metadata["reusableWorkflow"].(map[string]any)
		stateRaw, _ := json.Marshal(state)
		var saved struct {
			TemplateID       string        `json:"templateId"`
			TemplateRevision int           `json:"templateRevision"`
			Definition       cw.Definition `json:"definition"`
		}
		if json.Unmarshal(stateRaw, &saved) != nil || saved.TemplateID != templateID || saved.TemplateRevision != request.TemplateRevision || !reflect.DeepEqual(saved.Definition, definition) {
			return cw.BadRequest("画布实例与模板修订不一致，请重新添加工作流")
		}
		slotID, _ := slot["id"].(string)
		if !workflowIdentifier(slotID, 80) {
			return ErrInvalid
		}
		old, _ := slot["metadata"].(map[string]any)
		binding, _ := old["workflowSlot"].(map[string]any)
		if binding["role"] != "operation" || binding["mediaType"] != "image" {
			return cw.BadRequest("图片槽位与模板不一致，请重新添加工作流")
		}
		for key := range old {
			switch key {
			case "workflowSlot", "nodeRole", "status", "model", "prompt", "composerContent", "size", "quality", "count":
			default:
				return cw.BadRequest("图片槽位包含已有数据，请重新添加工作流")
			}
		}
		textSlotID := ""
		if textWorkflow {
			textSlotID, _ = textSlot["id"].(string)
			if !workflowIdentifier(textSlotID, 80) {
				return cw.BadRequest("工作流文本输入槽不存在，请重新添加工作流")
			}
			text, err := teamWorkflowTextValue(textSlot, textInput, request.InstanceID, controlParent)
			if err != nil {
				return err
			}
			templatePrompt, _ := node.Config["prompt"].(string)
			prompt, err := teamWorkflowTextPrompt(templatePrompt, textInput.ID, text)
			if err != nil {
				return err
			}
			node.Config["prompt"] = prompt
		}
		matched := 0
		for _, edge := range doc.Connections {
			if textWorkflow && edge["toNodeId"] == textSlotID {
				return cw.BadRequest("文本输入槽不能连接其他上游节点")
			}
			if edge["toNodeId"] == slotID {
				if !textWorkflow || edge["fromNodeId"] != textSlotID {
					return cw.BadRequest("图片步骤的输入连线与模板不一致")
				}
				matched++
			}
		}
		if textWorkflow && matched != 1 {
			return cw.BadRequest("图片步骤的输入连线与模板不一致")
		}
		slot["metadata"] = map[string]any{
			"workflowSlot": binding, "nodeRole": "result", "status": "idle",
			"model": node.Config["modelOption"], "prompt": node.Config["prompt"], "composerContent": node.Config["prompt"],
			"size": node.Config["size"], "quality": node.Config["quality"], "count": "1",
		}
		patch, err := json.Marshal(map[string]any{"nodes": doc.Nodes})
		if err != nil {
			return err
		}
		nodesRaw, err := json.Marshal(doc.Nodes)
		if err != nil {
			return err
		}
		if err := protectGenerationNodes(tx, service, member.TeamID, request.CanvasID, nodesRaw); err != nil {
			return err
		}
		summary, _, err := service.CommitUserCanvasDocument(member.TeamID, request.CanvasID, request.CanvasRevision, patch)
		if err != nil {
			return err
		}
		if summary.Revision <= request.CanvasRevision {
			return ErrGenerationChanged
		}
		runID := kernel.NewID()
		operation, err := workflowDigest([]string{member.TeamID, runID, node.ID})
		if err != nil {
			return err
		}
		row := model.TeamCanvasWorkflowRun{
			ID: runID, TeamID: member.TeamID, MemberID: member.ID, ClientOperationID: request.ClientOperationID, RequestHash: hash,
			CanvasID: request.CanvasID, InstanceID: request.InstanceID, TemplateID: templateID, TemplateRevision: request.TemplateRevision,
			TemplateName: template.Name, SourceCanvasRevision: request.CanvasRevision, CanvasRevision: summary.Revision,
			NodeID: node.ID, NodeTitle: node.Title, CanvasNodeID: slotID, StepOperationID: "team-workflow:" + operation, Status: "waiting_confirmation",
		}
		if err := tx.Create(&row).Error; err != nil {
			return err
		}
		result = teamWorkflowRunView(row)
		return nil
	})
	return result, err
}

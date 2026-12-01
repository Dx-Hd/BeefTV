package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"io"
	"reflect"
	"strings"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

const teamWorkflowChainPrefix = "team-workflow-chain:"

func isTeamWorkflowChain(row model.TeamCanvasWorkflowRun) bool {
	return strings.HasPrefix(row.StepOperationID, teamWorkflowChainPrefix)
}

type workflowChainCanvas struct {
	Revision    int64            `json:"revision"`
	Nodes       []map[string]any `json:"nodes"`
	Connections []map[string]any `json:"connections"`
}

func readWorkflowChainCanvas(raw []byte) (workflowChainCanvas, error) {
	var doc workflowChainCanvas
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := decoder.Decode(&doc); err != nil {
		return doc, err
	}
	return doc, nil
}

func workflowChainSlots(doc workflowChainCanvas, instanceID, templateID string, revision int, graph workflowImageGraph, orderInputs bool) (map[string]map[string]any, error) {
	ids := map[string]bool{}
	wanted := map[string]bool{}
	for _, node := range graph.Order {
		wanted[node.ID] = true
	}
	if graph.Text != nil {
		wanted[graph.Text.Node.ID] = true
	}
	var control map[string]any
	slots := map[string]map[string]any{}
	for _, item := range doc.Nodes {
		id, _ := item["id"].(string)
		if id == "" || ids[id] {
			return nil, cw.BadRequest("画布节点重复或缺失，请重新添加工作流")
		}
		ids[id] = true
		if id == instanceID {
			control = item
		}
		metadata, _ := item["metadata"].(map[string]any)
		binding, _ := metadata["workflowSlot"].(map[string]any)
		if binding["instanceId"] != instanceID {
			continue
		}
		nodeID, _ := binding["nodeId"].(string)
		isText := graph.Text != nil && nodeID == graph.Text.Node.ID
		validType := item["type"] == "image" && binding["role"] == "operation" && binding["mediaType"] == "image"
		if isText {
			validType = item["type"] == "text" && binding["role"] == "input" && binding["mediaType"] == "text"
		}
		if !workflowIdentifier(id, 80) || !wanted[nodeID] || slots[nodeID] != nil || !validType {
			return nil, cw.BadRequest("工作流图片槽位重复或不匹配")
		}
		slots[nodeID] = item
	}
	wantedCount := len(graph.Order)
	if graph.Text != nil {
		wantedCount++
	}
	if control == nil || control["type"] != "workflow-control" || len(slots) != wantedCount {
		return nil, cw.BadRequest("工作流实例或图片槽位不存在")
	}
	parent, _ := control["parentId"].(string)
	if parent == "" {
		return nil, cw.BadRequest("工作流容器不存在")
	}
	frame := false
	for _, item := range doc.Nodes {
		if item["id"] == parent && item["type"] == "reusable-workflow" {
			frame = true
		}
	}
	if !frame {
		return nil, cw.BadRequest("工作流容器不存在")
	}
	metadata, _ := control["metadata"].(map[string]any)
	state, _ := metadata["reusableWorkflow"].(map[string]any)
	raw, err := json.Marshal(state)
	if err != nil {
		return nil, err
	}
	var saved struct {
		TemplateID       string        `json:"templateId"`
		TemplateRevision int           `json:"templateRevision"`
		Definition       cw.Definition `json:"definition"`
	}
	if json.Unmarshal(raw, &saved) != nil || saved.TemplateID != templateID || saved.TemplateRevision != revision {
		return nil, cw.BadRequest("画布实例与模板修订不一致")
	}
	savedGraph, err := teamWorkflowImageGraph(saved.Definition)
	structural := graph
	if graph.Text != nil {
		copyText := *graph.Text
		copyText.CanvasNodeID, copyText.Value = "", ""
		structural.Text = &copyText
	}
	if err != nil || !reflect.DeepEqual(savedGraph, structural) {
		return nil, cw.BadRequest("画布实例与原工作流步骤不一致")
	}
	if graph.Text != nil {
		textSlot := slots[graph.Text.Node.ID]
		if textSlot["parentId"] != parent {
			return nil, cw.BadRequest("工作流文本槽位不在原容器内")
		}
		textID, _ := textSlot["id"].(string)
		targetID, _ := slots[graph.Text.Target]["id"].(string)
		for _, edge := range doc.Connections {
			if edge["toNodeId"] == textID || (edge["fromNodeId"] == textID && edge["toNodeId"] != targetID) {
				return nil, cw.BadRequest("工作流文本连线已变化")
			}
		}
	}
	for _, node := range graph.Order {
		slot := slots[node.ID]
		if slot["parentId"] != parent {
			return nil, cw.BadRequest("工作流图片槽位不在原容器内")
		}
		id, _ := slot["id"].(string)
		expected := make([]string, 0, len(graph.Inputs[node.ID]))
		for _, parent := range graph.Inputs[node.ID] {
			parentID, _ := slots[parent]["id"].(string)
			expected = append(expected, parentID)
		}
		indices := []int{}
		incoming := map[string]map[string]any{}
		textEdges := 0
		for index, edge := range doc.Connections {
			if edge["toNodeId"] != id {
				continue
			}
			from, _ := edge["fromNodeId"].(string)
			if graph.Text != nil && node.ID == graph.Text.Target && from == slots[graph.Text.Node.ID]["id"] {
				textEdges++
				continue
			}
			if from == "" || incoming[from] != nil {
				return nil, cw.BadRequest("图片步骤的参考连线已变化")
			}
			indices = append(indices, index)
			incoming[from] = edge
		}
		if graph.Text != nil && node.ID == graph.Text.Target && textEdges != 1 {
			return nil, cw.BadRequest("工作流文本连线已变化")
		}
		if len(indices) != len(expected) {
			return nil, cw.BadRequest("图片步骤的参考连线已变化")
		}
		for index, from := range expected {
			edge := incoming[from]
			if edge == nil || (!orderInputs && doc.Connections[indices[index]]["fromNodeId"] != from) {
				return nil, cw.BadRequest("图片步骤的参考连线或顺序已变化")
			}
			if orderInputs {
				doc.Connections[indices[index]] = edge
			}
		}
	}
	return slots, nil
}

func workflowChainSlotsMatchSteps(slots map[string]map[string]any, steps []model.TeamCanvasWorkflowRunStep) bool {
	for _, step := range steps {
		if slots[step.NodeID]["id"] != step.CanvasNodeID {
			return false
		}
	}
	return true
}

func validateWorkflowImageSlot(slot map[string]any) error {
	old, _ := slot["metadata"].(map[string]any)
	for key := range old {
		switch key {
		case "workflowSlot", "nodeRole", "status", "model", "prompt", "composerContent", "size", "quality", "count":
		default:
			return cw.BadRequest("图片槽位包含已有数据，请重新添加工作流")
		}
	}
	return nil
}

func prepareWorkflowImageSlot(slot map[string]any, node cw.Node, prompt string) error {
	if err := validateWorkflowImageSlot(slot); err != nil {
		return err
	}
	old, _ := slot["metadata"].(map[string]any)
	binding, _ := old["workflowSlot"].(map[string]any)
	slot["metadata"] = map[string]any{
		"workflowSlot": binding, "nodeRole": "result", "status": "idle", "model": node.Config["modelOption"],
		"prompt": prompt, "composerContent": prompt, "size": node.Config["size"], "quality": node.Config["quality"], "count": "1",
	}
	return nil
}

func workflowChainReferenceReady(metadata map[string]any) bool {
	status, _ := metadata["taskStatus"].(string)
	submission, _ := metadata["generationSubmissionState"].(string)
	if metadata["status"] == "loading" || status == "queued" || status == "running" || submission == "submitting" || submission == "unknown" || metadata["resourceReloadAvailable"] == true || metadata["taskStage"] == "submission_unknown" {
		return false
	}
	if submission == "accepted" && status != "succeeded" && status != "failed" && status != "cancelled" {
		return false
	}
	switch metadata["generationErrorCode"] {
	case "submission_uncertain", "results_missing", "canvas_conflict", "download_failed", "result_apply_failed":
		return false
	}
	return true
}

func workflowChainSteps(tx *gorm.DB, row model.TeamCanvasWorkflowRun) ([]model.TeamCanvasWorkflowRunStep, error) {
	var steps []model.TeamCanvasWorkflowRunStep
	if err := tx.Where("team_id = ? AND run_id = ?", row.TeamID, row.ID).Order("sequence ASC").Find(&steps).Error; err != nil {
		return nil, err
	}
	if len(steps) < 2 {
		return nil, ErrGenerationReview
	}
	for i := range steps {
		digest, err := workflowDigest([]string{row.TeamID, row.ID, steps[i].NodeID})
		if err != nil || steps[i].Sequence != i || !validWorkflowAttempt(steps[i].StepOperationID, teamWorkflowChainPrefix+digest) {
			return nil, ErrGenerationReview
		}
	}
	if _, err := frozenWorkflowImageGraph(steps); err != nil {
		return nil, err
	}
	return steps, nil
}

func workflowChainView(tx *gorm.DB, row model.TeamCanvasWorkflowRun) (TeamWorkflowRun, error) {
	steps, err := workflowChainSteps(tx, row)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	graph, err := frozenWorkflowImageGraph(steps)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	view := teamWorkflowRunView(row)
	view.StepCount = len(steps)
	view.Steps = make([]cw.Step, 0, len(steps))
	active := -1
	for i, step := range steps {
		status := step.Status
		if status == "waiting_confirmation" {
			status = "pending"
		} else if status == "submitting" {
			status = "running"
		}
		view.Steps = append(view.Steps, cw.Step{NodeID: step.NodeID, Title: step.NodeTitle, Status: status, TaskID: step.TaskID, ResourceID: step.ResourceID, Error: step.Error})
		if step.StepOperationID == row.StepOperationID {
			active = i
		}
	}
	if active < 0 || steps[active].CanvasNodeID != row.CanvasNodeID || steps[active].NodeID != row.NodeID {
		return TeamWorkflowRun{}, ErrGenerationReview
	}
	view.StepIndex = active
	view.StepOperationID = row.StepOperationID
	view.ReferenceNodeID = steps[active].PreviousCanvasNodeID
	view.ReferenceResourceID = steps[active].ReferenceResourceID
	references, err := workflowImageReferences(steps, graph, steps[active])
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	for _, reference := range references {
		view.ReferenceNodeIDs = append(view.ReferenceNodeIDs, reference.CanvasID)
		view.ReferenceResourceIDs = append(view.ReferenceResourceIDs, reference.ResourceID)
	}
	view.Outputs = []cw.Output{}
	for _, nodeID := range graph.Outputs {
		for _, step := range steps {
			if step.NodeID == nodeID && step.Status == "succeeded" && step.ResourceID != "" {
				view.Outputs = append(view.Outputs, cw.Output{NodeID: nodeID, MediaType: "image", ResourceID: step.ResourceID})
			}
		}
	}
	return view, nil
}

func (s *CanvasWorkspace) startTeamWorkflowChain(tx *gorm.DB, member model.TeamMember, request TeamWorkflowStart, template model.TeamCanvasWorkflow, definition cw.Definition, hash string) (TeamWorkflowRun, error) {
	if !tx.Migrator().HasTable(&model.TeamCanvasWorkflowRunStep{}) {
		return TeamWorkflowRun{}, cw.BadRequest("团队工作流多步骤功能尚未完成数据库迁移")
	}
	graph, err := teamWorkflowImageGraph(definition)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	service := s.canvas.WithRepository(repository.New(tx))
	raw, err := service.UserCanvasProject(member.TeamID, request.CanvasID)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	doc, err := readWorkflowChainCanvas(raw)
	if err != nil || doc.Revision != request.CanvasRevision {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	slots, err := workflowChainSlots(doc, request.InstanceID, template.ID, request.TemplateRevision, graph, true)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if graph.Text != nil {
		textSlot := slots[graph.Text.Node.ID]
		parent, _ := textSlot["parentId"].(string)
		value, err := teamWorkflowTextValue(textSlot, graph.Text.Node, request.InstanceID, parent)
		if err != nil {
			return TeamWorkflowRun{}, err
		}
		graph.Text.CanvasNodeID, _ = textSlot["id"].(string)
		graph.Text.Value = value
		for _, node := range graph.Order {
			if _, err := workflowGraphPrompt(graph, node); err != nil {
				return TeamWorkflowRun{}, err
			}
		}
	}
	for _, node := range graph.Order {
		if err := validateWorkflowImageSlot(slots[node.ID]); err != nil {
			return TeamWorkflowRun{}, err
		}
	}
	prompt, err := workflowGraphPrompt(graph, graph.Order[0])
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if err := prepareWorkflowImageSlot(slots[graph.Order[0].ID], graph.Order[0], prompt); err != nil {
		return TeamWorkflowRun{}, err
	}
	patch, err := json.Marshal(map[string]any{"nodes": doc.Nodes, "connections": doc.Connections})
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	nodesRaw, err := json.Marshal(doc.Nodes)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if err := protectGenerationNodes(tx, service, member.TeamID, request.CanvasID, nodesRaw); err != nil {
		return TeamWorkflowRun{}, err
	}
	summary, _, err := service.CommitUserCanvasDocument(member.TeamID, request.CanvasID, request.CanvasRevision, patch)
	if err != nil {
		return TeamWorkflowRun{}, err
	}
	if summary.Revision <= request.CanvasRevision {
		return TeamWorkflowRun{}, ErrGenerationChanged
	}
	runID := kernel.NewID()
	graphVersion := 1
	for _, inputs := range graph.Inputs {
		if len(inputs) > 1 {
			graphVersion = 2
			break
		}
	}
	if graph.Text != nil {
		graphVersion = 3
	}
	steps := make([]model.TeamCanvasWorkflowRunStep, 0, len(graph.Order))
	for i, node := range graph.Order {
		frozen := frozenWorkflowImageNode{Version: graphVersion, Node: node, Parent: graph.Parents[node.ID]}
		if graphVersion >= 2 {
			frozen.Parents = append([]string(nil), graph.Inputs[node.ID]...)
		}
		if graph.Text != nil && graph.Text.Target == node.ID {
			frozen.Text = graph.Text
		}
		for index, output := range graph.Outputs {
			if output == node.ID {
				frozen.OutputIndex = index + 1
			}
		}
		nodeJSON, err := json.Marshal(frozen)
		if err != nil {
			return TeamWorkflowRun{}, err
		}
		digest, err := workflowDigest([]string{member.TeamID, runID, node.ID})
		if err != nil {
			return TeamWorkflowRun{}, err
		}
		canvasNodeID, _ := slots[node.ID]["id"].(string)
		step := model.TeamCanvasWorkflowRunStep{ID: kernel.NewID(), TeamID: member.TeamID, RunID: runID, Sequence: i, NodeID: node.ID, NodeTitle: node.Title, NodeJSON: string(nodeJSON), CanvasNodeID: canvasNodeID, StepOperationID: teamWorkflowChainPrefix + digest, Status: "pending"}
		if i == 0 {
			step.Status, step.CanvasRevision = "waiting_confirmation", summary.Revision
		}
		if frozen.Parent != "" {
			step.PreviousCanvasNodeID, _ = slots[frozen.Parent]["id"].(string)
		}
		steps = append(steps, step)
	}
	first := steps[0]
	row := model.TeamCanvasWorkflowRun{ID: runID, TeamID: member.TeamID, MemberID: member.ID, ClientOperationID: request.ClientOperationID, RequestHash: hash, CanvasID: request.CanvasID, InstanceID: request.InstanceID, TemplateID: template.ID, TemplateRevision: request.TemplateRevision, TemplateName: template.Name, SourceCanvasRevision: request.CanvasRevision, CanvasRevision: summary.Revision, NodeID: first.NodeID, NodeTitle: first.NodeTitle, CanvasNodeID: first.CanvasNodeID, StepOperationID: first.StepOperationID, Status: "waiting_confirmation"}
	if err := tx.Create(&row).Error; err != nil {
		return TeamWorkflowRun{}, err
	}
	if err := tx.Create(&steps).Error; err != nil {
		return TeamWorkflowRun{}, err
	}
	return workflowChainView(tx, row)
}

func (s *CanvasWorkspace) workflowResourceFingerprint(tx *gorm.DB, teamID, resourceID string) (string, error) {
	var resource model.Resource
	if err := tx.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, teamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return "", ErrGenerationChanged
		}
		return "", err
	}
	if s.resources == nil || resource.Size <= 0 || !strings.HasPrefix(strings.ToLower(resource.MimeType), "image/") {
		return "", ErrGenerationChanged
	}
	stream, err := s.resources.OpenOwnedRange(teamID, &resource, "")
	if err != nil {
		return "", ErrGenerationChanged
	}
	defer stream.Body.Close()
	hash := sha256.New()
	size, err := io.Copy(hash, stream.Body)
	if err != nil || size != resource.Size {
		return "", ErrGenerationChanged
	}
	var content [sha256.Size]byte
	copy(content[:], hash.Sum(nil))
	return generation.TeamWorkflowResourceFingerprint(resource, content)
}

func (s *CanvasWorkspace) lockWorkflowResource(tx *gorm.DB, teamID, resourceID, expected string) error {
	locked := tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, teamID, "image", model.ResourceStatusReady).UpdateColumn("id", gorm.Expr("id"))
	if locked.Error != nil {
		return locked.Error
	}
	if locked.RowsAffected != 1 {
		return ErrGenerationChanged
	}
	fingerprint, err := s.workflowResourceFingerprint(tx, teamID, resourceID)
	if err != nil {
		return err
	}
	if expected == "" || fingerprint != expected {
		return ErrGenerationChanged
	}
	return nil
}

func (s *CanvasWorkspace) PrepareNextTeamWorkflowStep(token, id, afterOperation string) (TeamWorkflowRun, error) {
	if !workflowIdentifier(id, 36) || !workflowIdentifier(afterOperation, 128) {
		return TeamWorkflowRun{}, ErrInvalid
	}
	var result TeamWorkflowRun
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var row model.TeamCanvasWorkflowRun
		if err := tx.Where("id = ? AND team_id = ?", id, member.TeamID).First(&row).Error; err != nil {
			return err
		}
		if row.MemberID != member.ID {
			return ErrForbidden
		}
		if !isTeamWorkflowChain(row) {
			return cw.BadRequest("该工作流没有下一步骤")
		}
		steps, err := workflowChainSteps(tx, row)
		if err != nil {
			return err
		}
		previous := -1
		for i := range steps {
			if steps[i].StepOperationID == afterOperation {
				previous = i
			}
		}
		if previous < 0 || steps[previous].Status != "succeeded" {
			return ErrGenerationReview
		}
		if row.StepOperationID != afterOperation {
			result, err = workflowChainView(tx, row)
			return err
		}
		if row.Status != "waiting_next" || previous+1 >= len(steps) || steps[previous+1].Status != "pending" {
			return ErrGenerationReview
		}
		old, next := steps[previous], steps[previous+1]
		if old.ResourceID == "" || old.DeliveryCanvasRevision <= 0 {
			return ErrGenerationReview
		}
		graph, err := frozenWorkflowImageGraph(steps)
		if err != nil {
			return err
		}
		references := make([]workflowImageReference, 0, len(graph.Inputs[next.NodeID]))
		for _, parentID := range graph.Inputs[next.NodeID] {
			var parent *model.TeamCanvasWorkflowRunStep
			for i := range steps {
				if steps[i].NodeID == parentID {
					parent = &steps[i]
					break
				}
			}
			if parent == nil || parent.Status != "succeeded" || parent.ResourceID == "" {
				return ErrGenerationReview
			}
			if err := s.lockWorkflowResource(tx, member.TeamID, parent.ResourceID, parent.ResourceFingerprint); err != nil {
				return err
			}
			references = append(references, workflowImageReference{NodeID: parent.NodeID, CanvasID: parent.CanvasNodeID, ResourceID: parent.ResourceID, Fingerprint: parent.ResourceFingerprint})
		}
		referenceID, referenceFingerprint := "", ""
		if len(references) > 0 {
			if references[0].CanvasID != next.PreviousCanvasNodeID {
				return ErrGenerationReview
			}
			referenceID, referenceFingerprint = references[0].ResourceID, references[0].Fingerprint
		}
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", row.CanvasID, member.TeamID, old.DeliveryCanvasRevision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		service := s.canvas.WithRepository(repository.New(tx))
		raw, err := service.UserCanvasProject(member.TeamID, row.CanvasID)
		if err != nil {
			return err
		}
		doc, err := readWorkflowChainCanvas(raw)
		if err != nil || doc.Revision != old.DeliveryCanvasRevision {
			return ErrGenerationChanged
		}
		slots, err := workflowChainSlots(doc, row.InstanceID, row.TemplateID, row.TemplateRevision, graph, false)
		if err != nil {
			return err
		}
		if !workflowChainSlotsMatchSteps(slots, steps) {
			return ErrGenerationChanged
		}
		if err := workflowGraphTextMatches(slots, graph, row.InstanceID); err != nil {
			return err
		}
		if slots[next.NodeID]["id"] != next.CanvasNodeID {
			return ErrGenerationChanged
		}
		for _, reference := range references {
			metadata, _ := slots[reference.NodeID]["metadata"].(map[string]any)
			var taskID string
			for _, parent := range steps {
				if parent.NodeID == reference.NodeID {
					taskID = parent.TaskID
					break
				}
			}
			if taskID == "" || metadata["taskId"] != taskID || metadata["storageKey"] != "resource:"+reference.ResourceID || !workflowChainReferenceReady(metadata) {
				return ErrGenerationChanged
			}
		}
		prompt, err := workflowGraphPrompt(graph, graph.Order[previous+1])
		if err != nil {
			return err
		}
		if err := prepareWorkflowImageSlot(slots[next.NodeID], graph.Order[previous+1], prompt); err != nil {
			return err
		}
		nodesRaw, err := json.Marshal(doc.Nodes)
		if err != nil {
			return err
		}
		if err := protectGenerationNodes(tx, service, member.TeamID, row.CanvasID, nodesRaw); err != nil {
			return err
		}
		patch, err := json.Marshal(map[string]any{"nodes": doc.Nodes})
		if err != nil {
			return err
		}
		summary, _, err := service.CommitUserCanvasDocument(member.TeamID, row.CanvasID, doc.Revision, patch)
		if err != nil {
			return err
		}
		if summary.Revision <= doc.Revision {
			return ErrGenerationChanged
		}
		var frozen frozenWorkflowImageNode
		if json.Unmarshal([]byte(next.NodeJSON), &frozen) != nil {
			return ErrGenerationReview
		}
		nodeJSON := next.NodeJSON
		if frozen.Version >= 2 {
			frozen.References = references
			encoded, err := json.Marshal(frozen)
			if err != nil {
				return err
			}
			nodeJSON = string(encoded)
		}
		updated := tx.Model(&model.TeamCanvasWorkflowRunStep{}).Where("id = ? AND team_id = ? AND run_id = ? AND status = ? AND node_json = ?", next.ID, member.TeamID, row.ID, "pending", next.NodeJSON).Updates(map[string]any{"status": "waiting_confirmation", "canvas_revision": summary.Revision, "reference_resource_id": referenceID, "reference_fingerprint": referenceFingerprint, "node_json": nodeJSON})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		updated = tx.Model(&model.TeamCanvasWorkflowRun{}).Where("id = ? AND team_id = ? AND status = ? AND step_operation_id = ?", row.ID, member.TeamID, "waiting_next", afterOperation).Updates(map[string]any{"status": "waiting_confirmation", "node_id": next.NodeID, "node_title": next.NodeTitle, "canvas_node_id": next.CanvasNodeID, "step_operation_id": next.StepOperationID, "canvas_revision": summary.Revision, "confirmed_points": 0, "config_revision": 0, "rate_revision": 0, "charge_id": "", "task_id": "", "resource_id": "", "error": ""})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrGenerationChanged
		}
		if err := tx.Where("id = ? AND team_id = ?", row.ID, member.TeamID).First(&row).Error; err != nil {
			return err
		}
		result, err = workflowChainView(tx, row)
		return err
	})
	return result, err
}

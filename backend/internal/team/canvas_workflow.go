package team

import (
	"encoding/json"
	"errors"
	"strings"
	"unicode/utf8"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type WorkflowModelCatalog interface {
	ModelCatalog(token, teamID string) (ModelCatalog, error)
}

func (s *CanvasWorkspace) WorkflowOperations(token string, catalog WorkflowModelCatalog) ([]cw.Operation, error) {
	var member model.TeamMember
	if err := s.scopedDB(token, false, func(_ *gorm.DB, current model.TeamMember) error {
		member = current
		return nil
	}); err != nil {
		return nil, err
	}
	models := ModelCatalog{}
	if catalog != nil {
		var err error
		models, err = catalog.ModelCatalog(token, member.TeamID)
		if err != nil {
			return nil, errors.New("团队模型目录不可用")
		}
	}
	operations := make([]cw.Operation, 0)
	for _, operation := range cw.Operations() {
		switch operation.ID {
		case "generate.image", "generate.video", "generate.audio", "image.select", "image.crop", "image.resize", "video.crop", "video.frame", "video.audio", "video.trim", "video.merge", "video.depth":
		default:
			continue
		}
		if strings.HasPrefix(operation.ID, "generate.") {
			for i := range operation.Fields {
				if operation.Fields[i].Key != "modelOption" {
					continue
				}
				for _, candidate := range models.Models {
					if candidate.Capability == operation.OutputType {
						operation.Fields[i].Options = append(operation.Fields[i].Options, cw.FieldOption{Label: candidate.DisplayName, Value: candidate.ModelKey, Capabilities: candidate.CapabilityConfig})
					}
				}
				if len(operation.Fields[i].Options) == 0 {
					operation.UnavailableReason = "当前团队没有可用的已计价模型"
				}
			}
		}
		operations = append(operations, operation)
	}
	return operations, nil
}

func teamWorkflowDefinition(tx *gorm.DB, teamID string, definition cw.Definition, operations []cw.Operation) (cw.Definition, map[string]bool, error) {
	if definition.Version != 1 || len(definition.Nodes) == 0 || len(definition.Nodes) > 100 || len(definition.Edges) > 500 {
		return definition, nil, cw.BadRequest("工作流需要 1–100 个节点，且必须使用版本 1")
	}
	nodes := make(map[string]cw.Node, len(definition.Nodes))
	for _, node := range definition.Nodes {
		if node.SourceTaskID != "" {
			return definition, nil, cw.BadRequest("团队工作流暂不支持从原任务导入配方，请在编辑器中创建步骤")
		}
		if node.MediaType != "image" && node.MediaType != "video" && node.MediaType != "audio" && node.MediaType != "text" {
			return definition, nil, cw.BadRequest("工作流素材类型不支持")
		}
		switch node.Role {
		case "input", "constant":
			if node.OperationID != "" || node.OperationVersion != 0 || node.VideoDurationSourceNodeID != "" {
				return definition, nil, cw.BadRequest("输入或固定节点不能包含操作字段")
			}
		case "generation", "depth":
			expected := "generate." + node.MediaType
			if node.Role == "depth" {
				expected = "video.depth"
			}
			if (node.OperationID != "" && node.OperationID != expected) || (node.OperationVersion != 0 && node.OperationVersion != 1) {
				return definition, nil, cw.BadRequest("工作流节点角色与操作不一致")
			}
		case "operation":
		default:
			return definition, nil, cw.BadRequest("工作流节点角色不支持")
		}
		nodes[node.ID] = node
	}
	for _, edge := range definition.Edges {
		if _, ok := nodes[edge.From]; !ok {
			return definition, nil, cw.BadRequest("工作流连线引用了缺失节点")
		}
		if _, ok := nodes[edge.To]; !ok {
			return definition, nil, cw.BadRequest("工作流连线引用了缺失节点")
		}
	}
	definition.Nodes = append([]cw.Node(nil), definition.Nodes...)
	definition.Edges = append([]cw.Edge(nil), definition.Edges...)
	definition = cw.Normalize(definition)
	available := make(map[string]cw.Operation, len(operations))
	for _, operation := range operations {
		available[operation.ID] = operation
	}
	for _, node := range definition.Nodes {
		if node.Role == "operation" {
			operation, ok := available[node.OperationID]
			if !ok {
				return definition, nil, cw.BadRequest("团队工作流不支持此操作")
			}
			if strings.HasPrefix(node.OperationID, "generate.") {
				selected, _ := node.Config["modelOption"].(string)
				found := false
				if selected == "" {
					return definition, nil, cw.BadRequest("请选择团队中可用的已计价模型")
				}
				for _, field := range operation.Fields {
					if field.Key == "modelOption" {
						for _, option := range field.Options {
							found = found || option.Value == selected
						}
					}
				}
				if !found {
					return definition, nil, cw.BadRequest("请选择团队中可用的已计价模型")
				}
			}
		}
		if node.ResourceID != "" {
			if node.MediaType == "text" {
				return definition, nil, cw.BadRequest("文本节点不能引用媒体素材")
			}
			if _, err := cw.ReadyResource(repository.New(tx), teamID, node.ResourceID, node.MediaType); err != nil {
				return definition, nil, err
			}
		}
	}
	if _, err := cw.Validate(definition); err != nil {
		return definition, nil, cw.BadRequest(err.Error())
	}
	// Build the existing editor projection only from fields supplied in the public definition.
	recipes := cw.RecipesByNode{}
	for _, node := range definition.Nodes {
		if node.Role != "operation" || !strings.HasPrefix(node.OperationID, "generate.") {
			continue
		}
		modelOption, _ := node.Config["modelOption"].(string)
		channel, modelID, ok := strings.Cut(modelOption, "::")
		if !ok || channel == "" || modelID == "" {
			return definition, nil, cw.BadRequest("团队模型标识无效")
		}
		config := map[string]any{"model": modelID}
		for _, key := range []string{"size", "quality", "vquality", "videoSeconds", "seed"} {
			if value, ok := node.Config[key]; ok {
				config[key] = value
			}
		}
		input := map[string]any{"config": config}
		if prompt, ok := node.Config["prompt"]; ok {
			input["prompt"] = prompt
		}
		recipes[node.ID] = cw.Recipe{ChannelID: channel, Request: cw.RecipeRequest{Input: input}}
	}
	definition.PresentationVersion = 1
	definition = cw.EditorDefinition(definition, recipes)
	refs := map[string]bool{}
	for _, node := range definition.Nodes {
		if node.ResourceID != "" {
			refs[node.ResourceID] = true
		}
	}
	return definition, refs, nil
}

func teamWorkflowView(row model.TeamCanvasWorkflow) (cw.Template, error) {
	result := cw.Template{ID: row.ID, Revision: row.Revision, Name: row.Name, Description: row.Description, CreatedAt: row.CreatedAt, UpdatedAt: row.UpdatedAt}
	if err := json.Unmarshal([]byte(row.DefinitionJSON), &result.Definition); err != nil {
		return cw.Template{}, err
	}
	return result, nil
}

func teamWorkflowRevision(row model.TeamCanvasWorkflow) model.TeamCanvasWorkflowRevision {
	return model.TeamCanvasWorkflowRevision{TemplateID: row.ID, Revision: row.Revision, TeamID: row.TeamID, Name: row.Name, Description: row.Description, DefinitionJSON: row.DefinitionJSON}
}

func teamWorkflowRow(tx *gorm.DB, teamID, id string, revision int) (model.TeamCanvasWorkflow, error) {
	var row model.TeamCanvasWorkflow
	if err := tx.Where("team_id = ? AND id = ?", teamID, id).First(&row).Error; err != nil {
		return row, err
	}
	if revision == 0 || revision == row.Revision {
		return row, nil
	}
	var prior model.TeamCanvasWorkflowRevision
	if err := tx.Where("team_id = ? AND template_id = ? AND revision = ?", teamID, id, revision).First(&prior).Error; err != nil {
		return row, err
	}
	row.Revision, row.Name, row.Description, row.DefinitionJSON = prior.Revision, prior.Name, prior.Description, prior.DefinitionJSON
	return row, nil
}

func (s *CanvasWorkspace) Workflows(token string) ([]cw.Template, error) {
	result := []cw.Template{}
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		var rows []model.TeamCanvasWorkflow
		if err := tx.Where("team_id = ?", member.TeamID).Order("created_at DESC").Find(&rows).Error; err != nil {
			return err
		}
		for _, row := range rows {
			value, err := teamWorkflowView(row)
			if err != nil {
				return err
			}
			result = append(result, value)
		}
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) Workflow(token, id string, revision int) (cw.Template, error) {
	var result cw.Template
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		row, err := teamWorkflowRow(tx, member.TeamID, id, revision)
		if err != nil {
			return err
		}
		result, err = teamWorkflowView(row)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) PrepareWorkflow(token string, definition cw.Definition, templateID string, revision int, catalog WorkflowModelCatalog) (cw.Definition, error) {
	operations, err := s.WorkflowOperations(token, catalog)
	if err != nil {
		return definition, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if templateID != "" {
			if revision < 1 {
				return ErrInvalid
			}
			if _, err := teamWorkflowRow(tx, member.TeamID, templateID, revision); err != nil {
				return err
			}
		}
		definition, _, err = teamWorkflowDefinition(tx, member.TeamID, definition, operations)
		return err
	})
	return definition, err
}

func validTeamWorkflowName(name, description string) bool {
	return strings.TrimSpace(name) != "" && utf8.RuneCountInString(strings.TrimSpace(name)) <= 100 && len(description) <= 4000
}

func (s *CanvasWorkspace) CreateWorkflow(token string, request cw.CreateRequest, catalog WorkflowModelCatalog) (cw.Template, error) {
	var result cw.Template
	if !validTeamWorkflowName(request.Name, request.Description) {
		return result, cw.BadRequest("请输入 1–100 字的工作流名称，说明不超过 4000 字节")
	}
	operations, err := s.WorkflowOperations(token, catalog)
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		definition, refs, err := teamWorkflowDefinition(tx, member.TeamID, request.Definition, operations)
		if err != nil {
			return err
		}
		encoded, err := json.Marshal(definition)
		if err != nil {
			return err
		}
		row := model.TeamCanvasWorkflow{ID: kernel.NewID(), TeamID: member.TeamID, CreatorMemberID: member.ID, Revision: 1, Name: strings.TrimSpace(request.Name), Description: request.Description, DefinitionJSON: string(encoded)}
		if err := tx.Create(&row).Error; err != nil {
			return err
		}
		revision := teamWorkflowRevision(row)
		if err := tx.Create(&revision).Error; err != nil {
			return err
		}
		if err := cw.PersistReferences(tx, row.ID, member.TeamID, refs); err != nil {
			return err
		}
		result, err = teamWorkflowView(row)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) UpdateWorkflow(token, id string, request cw.UpdateRequest, catalog WorkflowModelCatalog) (cw.Template, error) {
	var result cw.Template
	if !validTeamWorkflowName(request.Name, request.Description) || request.ExpectedRevision < 1 {
		return result, cw.BadRequest("工作流名称、说明或版本无效")
	}
	operations, err := s.WorkflowOperations(token, catalog)
	if err != nil {
		return result, err
	}
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		row, err := teamWorkflowRow(tx, member.TeamID, id, 0)
		if err != nil {
			return err
		}
		if row.Revision != request.ExpectedRevision {
			return kernel.NewAppError(kernel.CodeConflict, "工作流已更新，请保留草稿并重新载入比较")
		}
		definition, refs, err := teamWorkflowDefinition(tx, member.TeamID, request.Definition, operations)
		if err != nil {
			return err
		}
		encoded, err := json.Marshal(definition)
		if err != nil {
			return err
		}
		next := row.Revision + 1
		updated := tx.Model(&model.TeamCanvasWorkflow{}).Where("id = ? AND team_id = ? AND revision = ?", id, member.TeamID, row.Revision).Updates(map[string]any{"revision": next, "name": strings.TrimSpace(request.Name), "description": request.Description, "definition_json": string(encoded)})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return kernel.NewAppError(kernel.CodeConflict, "工作流版本冲突")
		}
		row.Revision, row.Name, row.Description, row.DefinitionJSON = next, strings.TrimSpace(request.Name), request.Description, string(encoded)
		revision := teamWorkflowRevision(row)
		if err := tx.Create(&revision).Error; err != nil {
			return err
		}
		if err := cw.PersistReferences(tx, row.ID, member.TeamID, refs); err != nil {
			return err
		}
		row, err = teamWorkflowRow(tx, member.TeamID, id, 0)
		if err != nil {
			return err
		}
		result, err = teamWorkflowView(row)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) DeleteWorkflow(token, id string) error {
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		row, err := teamWorkflowRow(tx, member.TeamID, id, 0)
		if err != nil {
			return err
		}
		if err := tx.Where("owner_id = ? AND user_id = ?", row.ID, member.TeamID).Delete(&model.CanvasWorkflowResource{}).Error; err != nil {
			return err
		}
		if err := tx.Where("template_id = ? AND team_id = ?", row.ID, member.TeamID).Delete(&model.TeamCanvasWorkflowRevision{}).Error; err != nil {
			return err
		}
		return tx.Delete(&row).Error
	})
}

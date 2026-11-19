package team

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"time"
	"unicode/utf8"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/platform"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type mediaPolicy interface {
	RuntimePolicy() (platform.RuntimePolicySetting, error)
}

type CanvasWorkspace struct {
	db        *gorm.DB
	canvas    *canvas.Service
	resources *asset.Service
	policy    mediaPolicy
}

func NewCanvasWorkspace(db *gorm.DB, service *canvas.Service, resources *asset.Service, policy mediaPolicy) *CanvasWorkspace {
	return &CanvasWorkspace{db: db, canvas: service, resources: resources, policy: policy}
}

func (s *CanvasWorkspace) MaxBodyBytes() int64 { return s.canvas.RequestMaxBodyBytes() }

func (s *CanvasWorkspace) scoped(token string, write bool, fn func(*canvas.Service, model.TeamMember) error) error {
	return s.scopedDB(token, write, func(tx *gorm.DB, member model.TeamMember) error {
		return fn(s.canvas.WithRepository(repository.New(tx)), member)
	})
}

func (s *CanvasWorkspace) scopedDB(token string, write bool, fn func(*gorm.DB, model.TeamMember) error) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		member, err := authenticate(tx, token)
		if err != nil {
			return err
		}
		if write && member.Role != RoleAdmin && member.Role != RoleEditor {
			return ErrForbidden
		}
		if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		return fn(tx, member)
	})
}

func (s *CanvasWorkspace) Canvases(token string) ([]json.RawMessage, error) {
	var result []json.RawMessage
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = service.UserCanvasProjects(member.TeamID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) Canvas(token, canvasID string) (json.RawMessage, error) {
	var result json.RawMessage
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = service.UserCanvasProject(member.TeamID, canvasID)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CanvasRevision(token, canvasID string) (int64, error) {
	var revision int64
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		var current model.CanvasProject
		if err := tx.Select("revision").First(&current, "id = ? AND user_id = ?", canvasID, member.TeamID).Error; err != nil {
			return err
		}
		revision = current.Revision
		return nil
	})
	return revision, err
}

func assetRevision(document json.RawMessage) string {
	sum := sha256.Sum256(document)
	return hex.EncodeToString(sum[:])
}

func teamAssetDocument(document json.RawMessage) (json.RawMessage, error) {
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(document, &fields); err != nil || fields == nil {
		return nil, ErrInvalid
	}
	fields["teamRevision"], _ = json.Marshal(assetRevision(document))
	return json.Marshal(fields)
}

func (s *CanvasWorkspace) Assets(token string) ([]json.RawMessage, error) {
	var result []json.RawMessage
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		documents, err := service.UserAssets(member.TeamID)
		if err != nil {
			return err
		}
		result = make([]json.RawMessage, 0, len(documents))
		for _, document := range documents {
			item, err := teamAssetDocument(document)
			if err != nil {
				return err
			}
			result = append(result, item)
		}
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) Asset(token, assetID string) (json.RawMessage, error) {
	var result json.RawMessage
	err := s.scoped(token, false, func(service *canvas.Service, member model.TeamMember) error {
		document, err := service.UserAsset(member.TeamID, assetID)
		if err != nil {
			return err
		}
		result, err = teamAssetDocument(document)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) EditAsset(token, assetID, revision, title string, content *string) (json.RawMessage, error) {
	title = strings.TrimSpace(title)
	if title == "" || utf8.RuneCountInString(title) > 120 || len(revision) != 64 || (content != nil && (strings.TrimSpace(*content) == "" || utf8.RuneCountInString(*content) > 50000)) {
		return nil, ErrInvalid
	}
	var result json.RawMessage
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service := s.canvas.WithRepository(repository.New(tx))
		current, err := service.UserAsset(member.TeamID, assetID)
		if err != nil {
			return err
		}
		if assetRevision(current) != revision {
			return kernel.NewAppError(http.StatusConflict, "素材已被其他成员修改，请取消编辑并重新打开")
		}
		var record model.Asset
		if err := tx.First(&record, "id = ? AND user_id = ?", assetID, member.TeamID).Error; err != nil {
			return err
		}
		if (record.Kind == "text") != (content != nil) {
			return ErrInvalid
		}
		var document map[string]json.RawMessage
		if err := json.Unmarshal([]byte(record.PayloadJSON), &document); err != nil || document == nil {
			return ErrInvalid
		}
		document["title"], _ = json.Marshal(title)
		document["updatedAt"], _ = json.Marshal(time.Now().UTC().Format(time.RFC3339Nano))
		if content != nil {
			var data map[string]json.RawMessage
			if err := json.Unmarshal(document["data"], &data); err != nil || data == nil {
				return ErrInvalid
			}
			data["content"], _ = json.Marshal(*content)
			document["data"], _ = json.Marshal(data)
		}
		raw, err := json.Marshal(document)
		if err != nil {
			return err
		}
		if _, err := service.UpsertUserAsset(member.TeamID, raw); err != nil {
			return err
		}
		saved, err := service.UserAsset(member.TeamID, assetID)
		if err != nil {
			return err
		}
		result, err = teamAssetDocument(saved)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CreateAsset(token string, document json.RawMessage) (canvas.UserDataSummary, error) {
	var fields struct {
		ID string `json:"id"`
	}
	if err := json.Unmarshal(document, &fields); err != nil || strings.TrimSpace(fields.ID) == "" {
		return canvas.UserDataSummary{}, ErrInvalid
	}
	var result canvas.UserDataSummary
	err := s.scoped(token, true, func(service *canvas.Service, member model.TeamMember) error {
		_, err := service.UserAsset(member.TeamID, strings.TrimSpace(fields.ID))
		if err == nil {
			return kernel.NewAppError(http.StatusConflict, "素材已存在，请重新加载")
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		result, err = service.UpsertUserAsset(member.TeamID, document)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CreateCanvas(token string, document json.RawMessage) (canvas.UserDataSummary, error) {
	var fields struct {
		ID        string          `json:"id"`
		Revision  *int64          `json:"revision"`
		ProjectID string          `json:"projectId"`
		Nodes     json.RawMessage `json:"nodes"`
	}
	if err := json.Unmarshal(document, &fields); err != nil || strings.TrimSpace(fields.ID) == "" || fields.Revision == nil || *fields.Revision != 0 || strings.TrimSpace(fields.ProjectID) != "" {
		return canvas.UserDataSummary{}, ErrInvalid
	}
	if len(fields.Nodes) != 0 {
		if err := ValidateArtCritiqueCanvasNodes(nil, fields.Nodes); err != nil {
			return canvas.UserDataSummary{}, err
		}
	}
	var result canvas.UserDataSummary
	err := s.scoped(token, true, func(service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = service.UpsertUserCanvasProject(member.TeamID, document)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) DeleteCanvas(token, canvasID string, revision int64) error {
	canvasID = strings.TrimSpace(canvasID)
	if canvasID == "" || revision < 1 {
		return ErrInvalid
	}
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if member.Role != RoleAdmin {
			return ErrForbidden
		}
		var current model.CanvasProject
		if err := tx.First(&current, "id = ? AND user_id = ?", canvasID, member.TeamID).Error; err != nil {
			return err
		}
		if current.Revision != revision {
			return kernel.NewAppError(http.StatusConflict, "画布已被其他成员修改，请刷新后重试")
		}
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", canvasID, member.TeamID, revision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return kernel.NewAppError(http.StatusConflict, "画布已被其他成员修改，请刷新后重试")
		}
		if err := s.protectCanvasDrawingsFromDelete(tx, member.TeamID, canvasID); err != nil {
			return err
		}
		var active int64
		if err := tx.Model(&model.Task{}).Where("user_id = ? AND project_id = ? AND status IN ?", member.TeamID, canvasID, []model.TaskStatus{model.TaskStatusQueued, model.TaskStatusRunning}).Count(&active).Error; err != nil {
			return err
		}
		var reserved int64
		if err := tx.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND canvas_id = ? AND status = ?", member.TeamID, canvasID, "reserved").Count(&reserved).Error; err != nil {
			return err
		}
		if active > 0 || reserved > 0 {
			return kernel.NewAppError(http.StatusConflict, "画布仍有进行中或待结算的生成任务，请先完成核对")
		}
		if err := s.canvas.WithRepository(repository.New(tx)).DeleteUserCanvasProject(member.TeamID, canvasID); err != nil {
			return err
		}
		if current.ProjectID != "" {
			return tx.Model(&model.Project{}).Where("id = ? AND user_id = ?", current.ProjectID, member.TeamID).Updates(map[string]any{"revision": gorm.Expr("revision + 1"), "updated_at": time.Now().UTC()}).Error
		}
		return nil
	})
}

func (s *CanvasWorkspace) CommitCanvas(token, canvasID string, revision int64, document json.RawMessage) (canvas.UserDataSummary, json.RawMessage, error) {
	canvasID = strings.TrimSpace(canvasID)
	var fields map[string]json.RawMessage
	if err := json.Unmarshal(document, &fields); err != nil || fields == nil {
		return canvas.UserDataSummary{}, nil, ErrInvalid
	}
	if _, supplied := fields["projectId"]; supplied {
		return canvas.UserDataSummary{}, nil, ErrInvalid
	}
	var result canvas.UserDataSummary
	var saved json.RawMessage
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		service := s.canvas.WithRepository(repository.New(tx))
		if nodes, supplied := fields["nodes"]; supplied {
			if err := protectGenerationNodes(tx, service, member.TeamID, canvasID, nodes); err != nil {
				return err
			}
		}
		var err error
		result, saved, err = service.CommitUserCanvasDocument(member.TeamID, canvasID, revision, document)
		return err
	})
	return result, saved, err
}

type generationNodeBinding struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Metadata struct {
		TaskID string `json:"taskId"`
	} `json:"metadata"`
}

func protectGenerationNodes(tx *gorm.DB, service *canvas.Service, teamID, canvasID string, incoming json.RawMessage) error {
	if err := ValidateArtCritiqueCanvasNodes(nil, incoming); err != nil {
		if !errors.Is(err, ErrGenerationReview) {
			return err
		}
		current, readErr := service.UserCanvasProject(teamID, canvasID)
		if readErr != nil {
			return readErr
		}
		if err := ValidateArtCritiqueCanvasNodes(current, incoming); err != nil {
			return err
		}
	}
	var charges []model.TeamGenerationCharge
	if err := tx.Table("dxtv_team_generation_charges AS charges").Select("charges.node_id, charges.task_id").
		Joins("LEFT JOIN tasks ON tasks.id = charges.task_id AND tasks.user_id = charges.team_id").
		Where("charges.team_id = ? AND charges.canvas_id = ? AND (charges.status = ? OR tasks.status IN ?)", teamID, canvasID, "reserved", []model.TaskStatus{model.TaskStatusQueued, model.TaskStatusRunning}).Find(&charges).Error; err != nil {
		return err
	}
	if len(charges) == 0 {
		return nil
	}
	var next []generationNodeBinding
	if err := json.Unmarshal(incoming, &next); err != nil || next == nil {
		return ErrInvalid
	}
	raw, err := service.UserCanvasProject(teamID, canvasID)
	if err != nil {
		return err
	}
	var current struct {
		Nodes []generationNodeBinding `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &current); err != nil {
		return err
	}
	previous := make(map[string]generationNodeBinding, len(current.Nodes))
	for _, node := range current.Nodes {
		if _, exists := previous[node.ID]; !exists {
			previous[node.ID] = node
		}
	}
	replacements := make(map[string][]generationNodeBinding, len(next))
	for _, node := range next {
		replacements[node.ID] = append(replacements[node.ID], node)
	}
	for _, charge := range charges {
		before, exists := previous[charge.NodeID]
		if !exists || strings.TrimSpace(before.Metadata.TaskID) != charge.TaskID {
			continue
		}
		after := replacements[before.ID]
		if len(after) != 1 || after[0].Type != before.Type || strings.TrimSpace(after[0].Metadata.TaskID) != charge.TaskID {
			return kernel.NewAppError(http.StatusConflict, "生成节点仍在处理或积分核对中，暂不能删除或替换")
		}
	}
	return nil
}

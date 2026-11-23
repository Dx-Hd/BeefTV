package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type CanvasImportResult struct {
	Status      string   `json:"status"`
	ProjectIDs  []string `json:"projectIds"`
	AssetIDs    []string `json:"assetIds"`
	ResourceIDs []string `json:"resourceIds"`
	HasStaging  bool     `json:"hasStaging,omitempty"`
}

type canvasImportStageRecord struct {
	AttemptID    string                        `json:"attemptId"`
	LockIdentity string                        `json:"lockIdentity,omitempty"`
	RootIdentity string                        `json:"rootIdentity,omitempty"`
	Protocol     string                        `json:"protocol,omitempty"`
	Items        []asset.CanvasImportStageItem `json:"items"`
}

func (s *CanvasWorkspace) CanvasImportStatus(token, operationID string) (CanvasImportResult, error) {
	if !canvasImportOperationPattern.MatchString(operationID) {
		return CanvasImportResult{}, ErrInvalid
	}
	var result CanvasImportResult
	err := s.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		var row model.TeamCanvasImport
		if err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error; err != nil {
			return err
		}
		if row.Status == "committed" {
			if err := json.Unmarshal([]byte(row.ResultJSON), &result); err != nil {
				return err
			}
		} else {
			result = CanvasImportResult{Status: "staging", ProjectIDs: []string{}, AssetIDs: []string{}, ResourceIDs: []string{}}
		}
		var stages []json.RawMessage
		result.HasStaging = json.Unmarshal([]byte(row.StagingJSON), &stages) != nil || stages == nil || len(stages) > 0
		return nil
	})
	return result, err
}

func (s *CanvasWorkspace) ImportCanvasArchive(token, operationID string, raw []byte) (CanvasImportResult, error) {
	if !canvasImportOperationPattern.MatchString(operationID) {
		return CanvasImportResult{}, ErrInvalid
	}
	var principal model.TeamMember
	if err := s.scopedDB(token, true, func(_ *gorm.DB, member model.TeamMember) error { principal = member; return nil }); err != nil {
		return CanvasImportResult{}, err
	}
	digest := sha256.Sum256(raw)
	hash := hex.EncodeToString(digest[:])
	confirmed, exists, err := s.lookupCanvasImport(principal.TeamID, principal.ID, operationID, hash)
	if err != nil {
		return CanvasImportResult{}, err
	}
	if s.resources == nil {
		if exists {
			return confirmed, nil
		}
		return CanvasImportResult{}, canvasImportInvalid("团队资源导入暂不可用")
	}
	prepared, err := openTeamCanvasImportArchive(raw)
	if err != nil {
		if exists {
			return confirmed, nil
		}
		return CanvasImportResult{}, err
	}
	lock, lockIdentity, err := s.lockCanvasImport(principal.TeamID, principal.ID, operationID)
	if err != nil {
		if exists {
			return confirmed, nil
		}
		return CanvasImportResult{}, err
	}
	defer lock.Close()
	rootIdentity, err := s.resources.CanvasImportRootIdentity()
	if err != nil {
		if exists {
			return confirmed, nil
		}
		return CanvasImportResult{}, err
	}
	if err := s.recoverCanvasImportStages(token, principal, operationID, hash, lockIdentity, rootIdentity, prepared); err != nil && !exists {
		return CanvasImportResult{}, err
	}
	if exists {
		return confirmed, nil
	}
	if result, committed, err := s.lookupCanvasImport(principal.TeamID, principal.ID, operationID, hash); err != nil || committed {
		return result, err
	}
	stage, err := s.resources.PlanCanvasImport(principal.TeamID, prepared.files)
	if err != nil {
		return CanvasImportResult{}, err
	}
	projection, err := projectCanvasImport(prepared, stage.Items())
	if err != nil {
		return CanvasImportResult{}, err
	}
	attemptID := kernel.NewID()
	if result, exists, err := s.registerCanvasImportStage(token, principal, operationID, hash, attemptID, lockIdentity, rootIdentity, stage.Items()); err != nil || exists {
		return result, err
	}
	if err := stage.WriteWithCheckpoint(func(items []asset.CanvasImportStageItem) error {
		return s.updateCanvasImportStage(principal, operationID, attemptID, items)
	}); err != nil {
		return CanvasImportResult{}, s.finishCanvasImportStage(principal, operationID, attemptID, stage, false, err)
	}
	if err := s.updateCanvasImportStage(principal, operationID, attemptID, stage.Items()); err != nil {
		return CanvasImportResult{}, s.finishCanvasImportStage(principal, operationID, attemptID, stage, false, err)
	}
	result, commitErr := s.commitCanvasImport(token, principal, operationID, hash, attemptID, stage, projection)
	committed := false
	if commitErr == nil {
		committed = canvasImportResultOwnsStage(result, stage.Items())
	} else {
		confirmed, exists, err := s.lookupCanvasImport(principal.TeamID, principal.ID, operationID, hash)
		if err != nil {
			return CanvasImportResult{}, errors.Join(commitErr, fmt.Errorf("导入结果尚无法确认，请使用原操作重试：%w", err))
		}
		if exists {
			result, committed, commitErr = confirmed, canvasImportResultOwnsStage(confirmed, stage.Items()), nil
		}
	}
	if err := s.finishCanvasImportStage(principal, operationID, attemptID, stage, committed, commitErr); err != nil {
		return CanvasImportResult{}, err
	}
	return result, nil
}

func (s *CanvasWorkspace) lookupCanvasImport(teamID, memberID, operationID, hash string) (CanvasImportResult, bool, error) {
	var row model.TeamCanvasImport
	err := s.db.Where("team_id = ? AND member_id = ? AND operation_id = ?", teamID, memberID, operationID).First(&row).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return CanvasImportResult{}, false, nil
	}
	if err != nil {
		return CanvasImportResult{}, false, err
	}
	if row.ContentHash != hash {
		return CanvasImportResult{}, false, kernel.NewAppError(http.StatusConflict, "导入操作编号已用于其他备份")
	}
	if row.Status != "committed" {
		return CanvasImportResult{}, false, nil
	}
	var result CanvasImportResult
	if err := json.Unmarshal([]byte(row.ResultJSON), &result); err != nil {
		return CanvasImportResult{}, false, err
	}
	return result, true, nil
}

func (s *CanvasWorkspace) registerCanvasImportStage(token string, expected model.TeamMember, operationID, hash, attemptID, lockIdentity, rootIdentity string, items []asset.CanvasImportStageItem) (CanvasImportResult, bool, error) {
	var result CanvasImportResult
	committed := false
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if member.TeamID != expected.TeamID || member.ID != expected.ID {
			return ErrForbidden
		}
		var row model.TeamCanvasImport
		err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			row = model.TeamCanvasImport{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: operationID, ContentHash: hash, Status: "staging", ResultJSON: "{}", StagingJSON: "[]"}
			if err := tx.Create(&row).Error; err != nil {
				return err
			}
		} else if err != nil {
			return err
		}
		if err := tx.Model(&model.TeamCanvasImport{}).Where("id = ?", row.ID).UpdateColumn("updated_at", gorm.Expr("updated_at")).Error; err != nil {
			return err
		}
		if err := tx.First(&row, "id = ?", row.ID).Error; err != nil {
			return err
		}
		if row.ContentHash != hash {
			return kernel.NewAppError(http.StatusConflict, "导入操作编号已用于其他备份")
		}
		if row.Status == "committed" {
			committed = true
			return json.Unmarshal([]byte(row.ResultJSON), &result)
		}
		if row.Status != "staging" {
			return canvasImportInvalid("导入操作状态无效")
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		if len(stages) >= 128 {
			return canvasImportInvalid("导入暂存记录过多，请联系管理员处理")
		}
		stages = append(stages, canvasImportStageRecord{AttemptID: attemptID, Protocol: "os-lock-v1", LockIdentity: lockIdentity, RootIdentity: rootIdentity, Items: items})
		encoded, err := json.Marshal(stages)
		if err != nil {
			return err
		}
		return tx.Model(&row).Updates(map[string]any{"staging_json": string(encoded), "updated_at": time.Now().UTC()}).Error
	})
	return result, committed, err
}

func (s *CanvasWorkspace) updateCanvasImportStage(member model.TeamMember, operationID, attemptID string, items []asset.CanvasImportStageItem) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		var row model.TeamCanvasImport
		if err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error; err != nil {
			return err
		}
		if err := tx.Model(&row).UpdateColumn("updated_at", gorm.Expr("updated_at")).Error; err != nil {
			return err
		}
		if err := tx.First(&row, "id = ?", row.ID).Error; err != nil {
			return err
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		found := false
		for index := range stages {
			if stages[index].AttemptID == attemptID {
				stages[index].Items = items
				found = true
				break
			}
		}
		if !found {
			return canvasImportInvalid("导入暂存记录不存在")
		}
		encoded, err := json.Marshal(stages)
		if err != nil {
			return err
		}
		return tx.Model(&row).UpdateColumn("staging_json", string(encoded)).Error
	})
}

func (s *CanvasWorkspace) commitCanvasImport(token string, expected model.TeamMember, operationID, hash, attemptID string, stage *asset.CanvasImportStage, projection *canvasImportProjection) (CanvasImportResult, error) {
	var result CanvasImportResult
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if member.TeamID != expected.TeamID || member.ID != expected.ID {
			return ErrForbidden
		}
		var row model.TeamCanvasImport
		if err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error; err != nil {
			return err
		}
		if err := tx.Model(&row).UpdateColumn("updated_at", gorm.Expr("updated_at")).Error; err != nil {
			return err
		}
		if err := tx.First(&row, "id = ?", row.ID).Error; err != nil {
			return err
		}
		if row.ContentHash != hash {
			return kernel.NewAppError(http.StatusConflict, "导入操作编号已用于其他备份")
		}
		if row.Status == "committed" {
			return json.Unmarshal([]byte(row.ResultJSON), &result)
		}
		if row.Status != "staging" {
			return canvasImportInvalid("导入操作状态无效")
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		found := false
		for _, item := range stages {
			if item.AttemptID == attemptID {
				found = true
				break
			}
		}
		if !found {
			return canvasImportInvalid("导入暂存记录不存在")
		}
		if err := stage.Publish(tx); err != nil {
			return err
		}
		svc := s.canvas.WithRepository(repository.New(tx))
		importedAssets := make([]model.Asset, 0, len(projection.assets))
		for _, document := range projection.assets {
			item, err := asset.AssetFromJSON(member.TeamID, document)
			if err != nil {
				return err
			}
			importedAssets = append(importedAssets, item)
		}
		if len(importedAssets) > 0 {
			created, err := svc.Library().PrepareAssetWrites(member.TeamID, importedAssets)
			if err != nil {
				return err
			}
			if created != len(importedAssets) {
				return kernel.NewAppError(http.StatusConflict, "导入素材身份已存在")
			}
			if err := tx.Create(&importedAssets).Error; err != nil {
				return err
			}
			for index, item := range importedAssets {
				var stored model.Asset
				if err := tx.Where("id = ? AND user_id = ?", item.ID, member.TeamID).First(&stored).Error; err != nil {
					return err
				}
				if !canvasImportJSONEqual(json.RawMessage(stored.PayloadJSON), projection.assets[index]) {
					return canvasImportInvalid("素材文档读回不一致")
				}
			}
		}
		result = CanvasImportResult{Status: "committed", AssetIDs: append([]string{}, projection.assetIDs...), ProjectIDs: []string{}, ResourceIDs: []string{}}
		for _, item := range stage.Items() {
			result.ResourceIDs = append(result.ResourceIDs, item.Resource.ID)
		}
		for _, project := range projection.projects {
			document, err := json.Marshal(project.value)
			if err != nil {
				return err
			}
			created, err := svc.UpsertUserCanvasProject(member.TeamID, document)
			if err != nil {
				return err
			}
			for _, drawing := range project.drawings {
				var existing int64
				if err := tx.Model(&model.CanvasDrawing{}).Unscoped().Where("user_id = ? AND drawing_id = ?", member.TeamID, drawing.id).Count(&existing).Error; err != nil {
					return err
				}
				if existing != 0 {
					return kernel.NewAppError(http.StatusConflict, "导入绘图身份已存在")
				}
				payload := map[string]any{"drawingId": drawing.id, "engine": "excalidraw", "revision": 0, "snapshot": drawing.source.Snapshot, "shapeCount": drawing.source.ShapeCount, "pageCount": drawing.source.PageCount}
				if drawing.preview != "" {
					payload["previewResourceId"] = strings.TrimPrefix(drawing.preview, "resource:")
				}
				if drawing.source.Render != nil {
					render := drawing.source.Render
					payload["render"] = canvas.CanvasDrawingRender{ResourceID: strings.TrimPrefix(drawing.render, "resource:"), StorageKey: drawing.render, PageID: render.PageID, Width: render.Width, Height: render.Height, MimeType: render.MimeType, Background: render.Background}
				}
				raw, err := json.Marshal(payload)
				if err != nil {
					return err
				}
				saved, err := svc.UpsertUserCanvasDrawing(member.TeamID, project.id, drawing.id, raw)
				if err != nil {
					return err
				}
				if saved.DrawingID != drawing.id || saved.Engine != "excalidraw" || saved.Revision < 1 || saved.ShapeCount != drawing.source.ShapeCount || saved.PageCount != drawing.source.PageCount {
					return canvasImportInvalid("绘图保存回执不一致")
				}
				confirmed, err := svc.UserCanvasDrawing(member.TeamID, project.id, drawing.id)
				if err != nil || confirmed.Revision != saved.Revision || confirmed.PreviewResourceID != strings.TrimPrefix(drawing.preview, "resource:") || !canvasImportJSONEqual(confirmed.Snapshot, drawing.source.Snapshot) {
					return canvasImportInvalid("绘图读回失败")
				}
				if drawing.source.Render != nil && (confirmed.Render == nil || confirmed.Render.ResourceID != strings.TrimPrefix(drawing.render, "resource:") || confirmed.Render.PageID != drawing.source.Render.PageID || confirmed.Render.Width != drawing.source.Render.Width || confirmed.Render.Height != drawing.source.Render.Height) {
					return canvasImportInvalid("绘图生成图读回失败")
				}
				if err := setImportedDrawingSummary(project.value, drawing.id, saved.Revision, saved.UpdatedAt.UTC().Format(time.RFC3339Nano), saved.ShapeCount, saved.PageCount); err != nil {
					return err
				}
			}
			if len(project.drawings) > 0 {
				project.value["revision"] = created.Revision
				document, err = json.Marshal(project.value)
				if err != nil {
					return err
				}
				if _, err = svc.UpsertUserCanvasProject(member.TeamID, document); err != nil {
					return err
				}
			}
			readback, err := svc.UserCanvasProject(member.TeamID, project.id)
			if err != nil {
				return err
			}
			saved, err := canvasImportObject(readback)
			if err != nil || saved["id"] != project.id {
				return canvasImportInvalid("画布读回失败")
			}
			for key, value := range project.value {
				if key == "revision" || key == "createdAt" || key == "updatedAt" || key == "viewport" {
					continue
				}
				if !canvasImportJSONEqual(value, saved[key]) {
					return canvasImportInvalid("画布内容读回不一致")
				}
			}
			result.ProjectIDs = append(result.ProjectIDs, project.id)
		}
		encoded, err := json.Marshal(result)
		if err != nil {
			return err
		}
		return tx.Model(&row).Updates(map[string]any{"status": "committed", "result_json": string(encoded), "updated_at": time.Now().UTC()}).Error
	})
	return result, err
}

func canvasImportJSONEqual(left, right any) bool {
	canonical := func(value any) ([]byte, error) {
		raw, err := json.Marshal(value)
		if err != nil {
			return nil, err
		}
		decoder := json.NewDecoder(bytes.NewReader(raw))
		decoder.UseNumber()
		var normalized any
		if err := decoder.Decode(&normalized); err != nil {
			return nil, err
		}
		return json.Marshal(normalized)
	}
	a, leftErr := canonical(left)
	b, rightErr := canonical(right)
	return leftErr == nil && rightErr == nil && bytes.Equal(a, b)
}

func canvasImportResultOwnsStage(result CanvasImportResult, items []asset.CanvasImportStageItem) bool {
	ids := map[string]bool{}
	for _, id := range result.ResourceIDs {
		ids[id] = true
	}
	for _, item := range items {
		if !ids[item.Resource.ID] {
			return false
		}
	}
	return true
}

func (s *CanvasWorkspace) finishCanvasImportStage(member model.TeamMember, operationID, attemptID string, stage *asset.CanvasImportStage, committed bool, cause error) error {
	if err := stage.Finish(committed); err != nil {
		return errors.Join(cause, fmt.Errorf("导入暂存清理未完成：%w", err))
	}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		var row model.TeamCanvasImport
		if err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error; err != nil {
			return err
		}
		if err := tx.Model(&row).UpdateColumn("updated_at", gorm.Expr("updated_at")).Error; err != nil {
			return err
		}
		if err := tx.First(&row, "id = ?", row.ID).Error; err != nil {
			return err
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		filtered := stages[:0]
		for _, item := range stages {
			if item.AttemptID != attemptID {
				filtered = append(filtered, item)
			}
		}
		encoded, err := json.Marshal(filtered)
		if err != nil {
			return err
		}
		return tx.Model(&row).UpdateColumn("staging_json", string(encoded)).Error
	})
	if err != nil {
		return errors.Join(cause, fmt.Errorf("导入暂存记录未清理：%w", err))
	}
	return cause
}

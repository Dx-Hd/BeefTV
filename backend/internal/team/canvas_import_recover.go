package team

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func (s *CanvasWorkspace) recoverCanvasImportStages(token string, member model.TeamMember, operationID, hash, lockIdentity, rootIdentity string, prepared *canvasImportPrepared) error {
	var row model.TeamCanvasImport
	err := s.db.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return nil
	}
	if err != nil {
		return err
	}
	if row.ContentHash != hash {
		return canvasImportInvalid("导入操作编号已用于其他备份")
	}
	var stages []canvasImportStageRecord
	if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
		return err
	}
	files := map[string][]byte{}
	for _, file := range prepared.files {
		digest := sha256.Sum256(file.Data)
		files[hex.EncodeToString(digest[:])] = file.Data
	}
	for _, stage := range stages {
		if stage.Protocol != "os-lock-v1" || stage.LockIdentity != lockIdentity || stage.RootIdentity != rootIdentity {
			continue
		}
		complete := true
		for _, item := range stage.Items {
			expected, found := files[item.ContentHash]
			if !found {
				complete = false
				continue
			}
			cleaned, published, err := s.recoverCanvasImportItem(token, member, operationID, hash, stage, item, expected)
			if err != nil {
				return err
			}
			if !cleaned {
				complete = false
				continue
			}
			if err := s.resources.FinishRecoveredCanvasImportItem(item, published); err != nil {
				return err
			}
		}
		if complete {
			if err := s.removeRecoveredCanvasImportStage(token, member, operationID, hash, stage); err != nil {
				return err
			}
		}
	}
	return nil
}

func (s *CanvasWorkspace) recoverCanvasImportItem(token string, expectedMember model.TeamMember, operationID, hash string, expectedStage canvasImportStageRecord, item asset.CanvasImportStageItem, data []byte) (bool, bool, error) {
	var cleaned, published bool
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		if member.TeamID != expectedMember.TeamID || member.ID != expectedMember.ID {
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
		if row.ContentHash != hash || (row.Status != "staging" && row.Status != "committed") {
			return canvasImportInvalid("导入操作状态无效")
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		found := false
		for _, stage := range stages {
			if stage.AttemptID == expectedStage.AttemptID && canvasImportJSONEqual(stage, expectedStage) {
				found = true
				break
			}
		}
		if !found {
			return nil
		}
		if row.Status == "committed" {
			var result CanvasImportResult
			if err := json.Unmarshal([]byte(row.ResultJSON), &result); err != nil || result.Status != "committed" {
				return canvasImportInvalid("导入回执无效")
			}
			for _, id := range result.ResourceIDs {
				if id == item.Resource.ID {
					published = true
					break
				}
			}
		}
		var err error
		cleaned, err = s.resources.RecoverCanvasImportFile(tx, member.TeamID, item, data, published)
		return err
	})
	return cleaned, published, err
}

func (s *CanvasWorkspace) removeRecoveredCanvasImportStage(token string, expected model.TeamMember, operationID, hash string, original canvasImportStageRecord) error {
	return s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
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
			return canvasImportInvalid("导入操作状态无效")
		}
		var stages []canvasImportStageRecord
		if err := json.Unmarshal([]byte(row.StagingJSON), &stages); err != nil {
			return err
		}
		filtered := stages[:0]
		for _, stage := range stages {
			if stage.AttemptID != original.AttemptID || !canvasImportJSONEqual(stage, original) {
				filtered = append(filtered, stage)
			}
		}
		encoded, err := json.Marshal(filtered)
		if err != nil {
			return err
		}
		return tx.Model(&row).UpdateColumn("staging_json", string(encoded)).Error
	})
}

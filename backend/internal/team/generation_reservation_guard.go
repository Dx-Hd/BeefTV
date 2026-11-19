package team

import (
	"gorm.io/gorm"

	"infinite-canvas/backend/internal/model"
)

// A canvas edit cannot erase the billing identity of an unfinished operation.
// The account row is locked by the caller before this check and reservation.
func requireNoReservedNodeCharge(tx *gorm.DB, teamID, canvasID, nodeID string) error {
	var count int64
	if err := tx.Model(&model.TeamGenerationCharge{}).
		Where("team_id = ? AND canvas_id = ? AND node_id = ? AND status = ? AND kind IN ?", teamID, canvasID, nodeID, "reserved", []string{"image", "video", "audio", "upscale"}).
		Count(&count).Error; err != nil {
		return err
	}
	if count != 0 {
		return ErrGenerationReview
	}
	return nil
}

package team

import (
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func ReconcileArtCritiqueCharge(_ *gorm.DB, charge model.TeamGenerationCharge) (bool, error) {
	if charge.Kind != "art-critique" {
		return false, nil
	}
	return true, nil
}

func ArtCritiqueGenericResolutionBlocked(charge model.TeamGenerationCharge) bool {
	return charge.Kind == "art-critique"
}

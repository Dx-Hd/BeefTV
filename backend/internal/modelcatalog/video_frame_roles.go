package modelcatalog

import (
	"slices"
	"infinite-canvas/backend/internal/model"
)

func VideoFrameRolesSupported(profile *VideoCapabilityConfig, operation, roles string) bool {
	return profile != nil && model.ValidVideoFrameRoles(roles) && slices.Contains(profile.Operations, operation) && slices.Contains(profile.OperationFrameRoles[operation], roles)
}

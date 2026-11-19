package modelcatalog

import (
	"errors"

	"infinite-canvas/backend/internal/platform"
	"infinite-canvas/backend/internal/repository"
)

// HostedCatalogInTransaction avoids acquiring another connection while an
// admitted send owns the transaction. Frontend route health is not available
// in that transaction, so it must be rejected rather than reconstructed.
func HostedCatalogInTransaction(repo *repository.Repository) (*CatalogResponse, error) {
	if repo == nil || !repository.IsAtomicTransaction(repo.DB()) {
		return nil, errors.New("模型目录缺少事务")
	}
	enabled, err := platform.New(repo, nil, nil).FeatureEnabled(platform.FeatureFrontendModels)
	if err != nil {
		return nil, err
	}
	if enabled {
		return nil, errors.New("事务内无法安全读取前台模型目录")
	}
	channels, err := PublicSystemChannelCatalogFromRepo(repo, nil)
	if err != nil {
		return nil, err
	}
	response := NewCatalogResponse(CatalogSourceSystem, nil, channels)
	return &response, nil
}

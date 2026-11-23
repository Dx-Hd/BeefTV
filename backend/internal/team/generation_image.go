package team

import (
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func generationMaskReference(tx *gorm.DB, teamID string, document map[string]any, maskNodeID string) (*model.TeamMediaReference, error) {
	if maskNodeID == "" {
		return nil, nil
	}
	nodes, _ := document["nodes"].([]any)
	for _, item := range nodes {
		node, _ := item.(map[string]any)
		if node["id"] != maskNodeID || node["type"] != "image" {
			continue
		}
		metadata, _ := node["metadata"].(map[string]any)
		key, _ := metadata["storageKey"].(string)
		if !strings.HasPrefix(key, "resource:") || strings.TrimPrefix(key, "resource:") == "" {
			break
		}
		var resource model.Resource
		if err := tx.Select("id", "user_id", "kind", "status", "mime_type").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), teamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil {
			return nil, err
		}
		if !strings.EqualFold(resource.MimeType, "image/png") {
			break
		}
		return &model.TeamMediaReference{StorageKey: key}, nil
	}
	return nil, fmt.Errorf("%w：请选择当前团队已保存的 PNG 蒙版图片", ErrInvalid)
}

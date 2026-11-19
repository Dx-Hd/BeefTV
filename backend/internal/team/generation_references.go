package team

import (
	"errors"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

func generationReferenceCounts(document map[string]any, references []string) ([3]int, error) {
	var counts [3]int
	wanted := make(map[string]bool, len(references))
	for _, id := range references {
		wanted[id] = true
	}
	items, _ := document["nodes"].([]any)
	for _, item := range items {
		node, _ := item.(map[string]any)
		id, _ := node["id"].(string)
		if !wanted[id] {
			continue
		}
		switch node["type"] {
		case "image", "drawing", "media-conversion":
			counts[0]++
		case "video":
			counts[1]++
		case "audio":
			counts[2]++
		default:
			return counts, ErrGenerationMode
		}
		delete(wanted, id)
	}
	if len(wanted) != 0 {
		return counts, ErrGenerationMode
	}
	return counts, nil
}

func orderedMediaReferences(tx *gorm.DB, teamID string, document map[string]any, nodeID string, references []string, price points.Quote, special ...map[string]string) ([]string, error) {
	wanted := make(map[string]bool, len(references))
	for _, id := range references {
		wanted[id] = true
	}
	nodes := make(map[string]map[string]any)
	if items, ok := document["nodes"].([]any); ok {
		for _, item := range items {
			node, _ := item.(map[string]any)
			if id, ok := node["id"].(string); ok {
				nodes[id] = node
			}
		}
	}
	ordered := make([]string, 0, len(references))
	if edges, ok := document["connections"].([]any); ok {
		for _, item := range edges {
			edge, _ := item.(map[string]any)
			from, _ := edge["fromNodeId"].(string)
			to, _ := edge["toNodeId"].(string)
			if to != nodeID || !wanted[from] {
				continue
			}
			node := nodes[from]
			metadata, _ := node["metadata"].(map[string]any)
			key, _ := metadata["storageKey"].(string)
			kind, _ := node["type"].(string)
			if kind == "drawing" || kind == "media-conversion" {
				if len(special) != 1 || special[0][from] == "" {
					return nil, ErrGenerationMode
				}
				key, kind = special[0][from], "image"
			}
			switch kind {
			case "image":
				if !price.AllowImageReferences {
					if price.Kind == "image" {
						return nil, ErrGenerationPricing
					}
					return nil, ErrGenerationImages
				}
			case "video":
				if !price.AllowVideoReferences {
					return nil, ErrGenerationVideos
				}
			case "audio":
				if !price.AllowAudioReferences {
					return nil, ErrGenerationAudios
				}
			default:
				return nil, ErrGenerationMode
			}
			if from == nodeID || !strings.HasPrefix(key, "resource:") {
				return nil, ErrGenerationMode
			}
			var resource model.Resource
			if err := tx.Select("id", "user_id", "kind", "status", "mime_type").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), teamID, kind, model.ResourceStatusReady).First(&resource).Error; err != nil {
				if errors.Is(err, gorm.ErrRecordNotFound) {
					return nil, ErrGenerationMode
				}
				return nil, err
			}
			if !strings.HasPrefix(strings.ToLower(resource.MimeType), kind+"/") {
				return nil, ErrGenerationMode
			}
			ordered = append(ordered, from)
			delete(wanted, from)
		}
	}
	if len(wanted) != 0 {
		return nil, ErrGenerationMode
	}
	return ordered, nil
}

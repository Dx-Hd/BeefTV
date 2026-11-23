package team

import (
	"encoding/json"
	"sort"
	"strconv"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

type storyboardNodeReferenceResolver func(storyboardCanvasNode, string) (string, error)

func storyboardNodeReferences(tx *gorm.DB, domain operations.Domain, teamID, canvasID string, lock bool) storyboardNodeReferenceResolver {
	invalid := func() (string, error) {
		return "", kernel.BadAuthRequest("连接的团队素材未保存、已变化或不属于当前画布，请先同步")
	}
	resourceProofs := map[string]string{}
	var totalBytes int64
	resourceFingerprint := func(id, kind string) (string, error) {
		if assets.ValidID(id) != id || (kind != "image" && kind != "video" && kind != "audio") {
			return invalid()
		}
		key := kind + ":" + id
		if proof := resourceProofs[key]; proof != "" {
			return proof, nil
		}
		if len(resourceProofs) >= 60 {
			return "", kernel.BadAuthRequest("每次最多核对 60 个团队媒体资源")
		}
		if lock {
			result := tx.Model(&model.Resource{}).Where("id = ? AND user_id = ? AND kind = ? AND status = ?", id, teamID, kind, model.ResourceStatusReady).UpdateColumn("id", gorm.Expr("id"))
			if result.Error != nil {
				return "", result.Error
			}
			if result.RowsAffected != 1 {
				return invalid()
			}
		}
		var resource model.Resource
		if err := tx.Select("id", "size").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", id, teamID, kind, model.ResourceStatusReady).First(&resource).Error; err != nil || resource.Size < 1 {
			return invalid()
		}
		if resource.Size > (512<<20)-totalBytes {
			return "", kernel.BadAuthRequest("连接的团队媒体资源总量超过 512 MiB，请减少引用")
		}
		reader, ok := domain.(interface {
			StoryboardResourceFingerprint(string, string, string) (string, error)
		})
		if !ok {
			return invalid()
		}
		fingerprint, err := reader.StoryboardResourceFingerprint(teamID, id, kind)
		if err != nil || len(fingerprint) != 64 {
			return invalid()
		}
		totalBytes += resource.Size
		resourceProofs[key] = fingerprint
		return fingerprint, nil
	}
	return func(node storyboardCanvasNode, kind string) (string, error) {
		meta := node.Metadata
		if !generationSpecialReferenceReady(meta) {
			return invalid()
		}
		switch kind {
		case "image", "video", "audio":
			key := storyboardString(meta["storageKey"])
			id := assets.ResourceID(key)
			if id == "" || key != "resource:"+id {
				return invalid()
			}
			assetID := storyboardString(meta["assetId"])
			if assetID == "" {
				return invalid()
			}
			assetHash := ""
			if assetID != "" {
				if lock {
					result := tx.Model(&model.Asset{}).Where("id = ? AND user_id = ?", assetID, teamID).UpdateColumn("id", gorm.Expr("id"))
					if result.Error != nil {
						return "", result.Error
					}
					if result.RowsAffected != 1 {
						return invalid()
					}
				}
				var asset model.Asset
				if err := tx.Where("id = ? AND user_id = ?", assetID, teamID).First(&asset).Error; err != nil || asset.Kind != kind || asset.Status == model.AssetVersionStatusArchived {
					return invalid()
				}
				raw, err := domain.UserAsset(teamID, assetID)
				if err != nil {
					return invalid()
				}
				var document struct {
					ID     string `json:"id"`
					Kind   string `json:"kind"`
					Status string `json:"status"`
					Data   struct {
						StorageKey string `json:"storageKey"`
					} `json:"data"`
				}
				if json.Unmarshal(raw, &document) != nil || document.ID != assetID || document.Kind != kind || document.Status == "archived" || document.Data.StorageKey != key {
					return invalid()
				}
				assetHash = assetRevision(raw)
			}
			fingerprint, err := resourceFingerprint(id, kind)
			if err != nil {
				return "", err
			}
			return storyboardDigest([]any{kind, assetID, assetHash, fingerprint})
		case "drawing":
			id := storyboardString(meta["drawingId"])
			revision, err := strconv.ParseInt(storyboardNumber(meta["drawingRevision"]), 10, 64)
			if id == "" || err != nil || revision < 1 {
				return invalid()
			}
			if lock {
				result := tx.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND drawing_id = ? AND deleted_at IS NULL", teamID, canvasID, id).UpdateColumn("revision", gorm.Expr("revision"))
				if result.Error != nil {
					return "", result.Error
				}
				if result.RowsAffected != 1 {
					return invalid()
				}
			}
			var drawing model.CanvasDrawing
			if err := tx.Where("user_id = ? AND canvas_id = ? AND drawing_id = ? AND deleted_at IS NULL", teamID, canvasID, id).First(&drawing).Error; err != nil || drawing.Revision != revision || drawing.Engine != "excalidraw" || drawing.PageCount != 1 || drawing.ShapeCount < 0 || !json.Valid([]byte(drawing.SnapshotJSON)) {
				return invalid()
			}
			for key, expected := range map[string]int{"drawingShapeCount": drawing.ShapeCount, "drawingPageCount": drawing.PageCount} {
				if value, present := meta[key]; present {
					count, err := strconv.Atoi(storyboardNumber(value))
					if err != nil || count != expected {
						return invalid()
					}
				}
			}
			if engine := storyboardString(meta["drawingEngine"]); engine != "" && engine != drawing.Engine {
				return invalid()
			}
			ids := map[string]struct{}{}
			if assets.CollectOwnedDocumentReferences(drawing.SnapshotJSON, ids) != nil {
				return invalid()
			}
			for _, resourceID := range []string{drawing.PreviewResourceID, drawing.RenderResourceID} {
				if resourceID != "" {
					ids[resourceID] = struct{}{}
				}
			}
			if len(ids) > 60 {
				return invalid()
			}
			ordered := make([]string, 0, len(ids))
			for resourceID := range ids {
				ordered = append(ordered, resourceID)
			}
			sort.Strings(ordered)
			fingerprints := make([]string, 0, len(ordered))
			for _, resourceID := range ordered {
				var resource model.Resource
				if err := tx.Select("id", "kind").Where("id = ? AND user_id = ?", resourceID, teamID).First(&resource).Error; err != nil {
					return invalid()
				}
				fingerprint, err := resourceFingerprint(resourceID, resource.Kind)
				if err != nil {
					return "", err
				}
				fingerprints = append(fingerprints, fingerprint)
			}
			return storyboardDigest([]any{drawing.DrawingID, drawing.Revision, drawing.Engine, drawing.ShapeCount, drawing.PageCount, drawing.SnapshotJSON, drawing.RenderResourceID, drawing.RenderPageID, drawing.RenderWidth, drawing.RenderHeight, drawing.RenderMimeType, drawing.RenderBackground, drawing.RenderStorageKey, drawing.PreviewResourceID, fingerprints})
		case "character":
			character, err := resolveCanvasCharacterReference(tx, teamID, canvasID, meta, lock)
			if err != nil || character.Version.ID != storyboardString(meta["characterVersionId"]) {
				return invalid()
			}
			asset, version := character.Asset, character.Version
			actual, err := storyboardDigest(character.Definition)
			if err != nil {
				return "", err
			}
			saved, err := storyboardDigest(meta["characterDefinition"])
			if err != nil || actual != saved {
				return invalid()
			}
			covers := map[string]bool{}
			for _, field := range []string{"characterCoverUrl", "storageKey"} {
				locator := storyboardString(meta[field])
				if locator == "" {
					continue
				}
				resourceID := assets.ResourceID(locator)
				if resourceID == "" || (field == "storageKey" && locator != "resource:"+resourceID) {
					return invalid()
				}
				covers[resourceID] = true
			}
			ordered := make([]string, 0, len(covers))
			for resourceID := range covers {
				ordered = append(ordered, resourceID)
			}
			sort.Strings(ordered)
			coverProofs := make([]string, 0, len(ordered))
			for _, resourceID := range ordered {
				var count int64
				if err := tx.Model(&model.AssetRepresentation{}).Where("asset_version_id = ? AND resource_id = ? AND media_type = ?", version.ID, resourceID, "image").Count(&count).Error; err != nil || count < 1 {
					return invalid()
				}
				proof, err := resourceFingerprint(resourceID, "image")
				if err != nil {
					return "", err
				}
				coverProofs = append(coverProofs, proof)
			}
			return storyboardDigest([]any{asset.ID, asset.PrimaryVersionID, asset.Status, asset.Title, asset.PayloadJSON, version.ID, version.Status, version.Version, version.DefinitionJSON, coverProofs})
		default:
			return invalid()
		}
	}
}

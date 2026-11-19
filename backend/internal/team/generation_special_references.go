package team

import (
	"errors"
	"fmt"
	"math"
	"strconv"
	"strings"
	"unicode/utf16"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func specialGenerationReferences(tx *gorm.DB, teamID, canvasID string, document map[string]any, references []string) (map[string]string, error) {
	nodes := map[string]map[string]any{}
	occurrences := map[string]int{}
	items, _ := document["nodes"].([]any)
	for _, item := range items {
		node, _ := item.(map[string]any)
		id, _ := node["id"].(string)
		occurrences[id]++
		nodes[id] = node
	}
	resolved := map[string]string{}
	for _, id := range references {
		if occurrences[id] > 1 {
			return nil, ErrGenerationMode
		}
		node := nodes[id]
		metadata, _ := node["metadata"].(map[string]any)
		switch node["type"] {
		case "drawing":
			drawingID, _ := metadata["drawingId"].(string)
			revision, ok := generationReferenceInteger(metadata["drawingRevision"])
			if !ok || revision < 1 || drawingID == "" || !generationSpecialReferenceReady(metadata) {
				return nil, ErrGenerationMode
			}
			var drawing model.CanvasDrawing
			if err := tx.Where("user_id = ? AND canvas_id = ? AND drawing_id = ? AND deleted_at IS NULL", teamID, canvasID, drawingID).First(&drawing).Error; err != nil {
				if errors.Is(err, gorm.ErrRecordNotFound) {
					return nil, ErrGenerationMode
				}
				return nil, err
			}
			if drawing.Revision != revision || drawing.Engine != "excalidraw" || drawing.PageCount != 1 || drawing.RenderResourceID == "" || drawing.RenderPageID == "" || drawing.RenderWidth < 1 || drawing.RenderHeight < 1 || drawing.RenderMimeType != "image/png" || drawing.RenderBackground != "white" || (drawing.RenderStorageKey != "" && drawing.RenderStorageKey != "resource:"+drawing.RenderResourceID) {
				return nil, ErrGenerationMode
			}
			if engine, present := metadata["drawingEngine"]; present && engine != drawing.Engine {
				return nil, ErrGenerationMode
			}
			for name, expected := range map[string]int{"drawingShapeCount": drawing.ShapeCount, "drawingPageCount": drawing.PageCount} {
				if value, present := metadata[name]; present {
					count, ok := generationReferenceInteger(value)
					if !ok || count != int64(expected) {
						return nil, ErrGenerationMode
					}
				}
			}
			key := "resource:" + drawing.RenderResourceID
			if err := validateGenerationSpecialResource(tx, teamID, key, "image"); err != nil {
				return nil, err
			}
			resolved[id] = key
		case "media-conversion":
			state, _ := metadata["mediaConversion"].(map[string]any)
			key, _ := state["resultStorageKey"].(string)
			if state["status"] != "completed" || state["outputKind"] != "image" || key == "" || metadata["storageKey"] != key || !generationSpecialReferenceReady(metadata) {
				return nil, ErrGenerationMode
			}
			var sourceID string
			edges, _ := document["connections"].([]any)
			for _, item := range edges {
				edge, _ := item.(map[string]any)
				if edge["toNodeId"] != id {
					continue
				}
				from, _ := edge["fromNodeId"].(string)
				if sourceID != "" || from == "" {
					return nil, ErrGenerationMode
				}
				sourceID = from
			}
			source := nodes[sourceID]
			sourceMeta, _ := source["metadata"].(map[string]any)
			sourceKind, _ := source["type"].(string)
			sourceKey, _ := sourceMeta["storageKey"].(string)
			fingerprint, valid := conversionSourceFingerprint(source)
			if sourceID == "" || sourceID == id || occurrences[sourceID] != 1 || (sourceKind != "image" && sourceKind != "video") || state["sourceNodeId"] != sourceID || !valid || state["sourceFingerprint"] != fingerprint || !generationSpecialReferenceReady(sourceMeta) {
				return nil, ErrGenerationMode
			}
			if err := validateGenerationSpecialResource(tx, teamID, sourceKey, sourceKind); err != nil {
				return nil, err
			}
			if err := validateGenerationSpecialResource(tx, teamID, key, "image"); err != nil {
				return nil, err
			}
			resolved[id] = key
		}
	}
	return resolved, nil
}

func generationSpecialReferenceReady(metadata map[string]any) bool {
	status, _ := metadata["taskStatus"].(string)
	submission, _ := metadata["generationSubmissionState"].(string)
	if metadata["status"] == "loading" || status == "queued" || status == "running" || submission == "submitting" || submission == "unknown" || (submission == "accepted" && status != "succeeded" && status != "failed" && status != "cancelled") || metadata["resourceReloadAvailable"] == true || metadata["taskStage"] == "submission_unknown" {
		return false
	}
	switch metadata["generationErrorCode"] {
	case "submission_uncertain", "results_missing", "canvas_conflict", "download_failed", "result_apply_failed":
		return false
	}
	return true
}

func validateGenerationSpecialResource(tx *gorm.DB, teamID, key, kind string) error {
	if !strings.HasPrefix(key, "resource:") || len(key) == len("resource:") {
		return ErrGenerationMode
	}
	var resource model.Resource
	err := tx.Select("id", "user_id", "kind", "status", "mime_type").Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), teamID, kind, model.ResourceStatusReady).First(&resource).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return ErrGenerationMode
	}
	if err != nil {
		return err
	}
	if !strings.HasPrefix(strings.ToLower(resource.MimeType), kind+"/") {
		return ErrGenerationMode
	}
	return nil
}

func generationReferenceInteger(value any) (int64, bool) {
	valueNumber, ok := value.(float64)
	if !ok || math.IsNaN(valueNumber) || math.IsInf(valueNumber, 0) || valueNumber != math.Trunc(valueNumber) || valueNumber < 0 || valueNumber >= 9007199254740991 {
		return 0, false
	}
	return int64(valueNumber), true
}

func conversionSourceFingerprint(node map[string]any) (string, bool) {
	id, ok := node["id"].(string)
	if !ok || id == "" {
		return "", false
	}
	metadata, _ := node["metadata"].(map[string]any)
	parts := make([][]uint16, 0, 8)
	parts = append(parts, utf16.Encode([]rune(id)))
	for _, field := range []string{"storageKey", "content", "mimeType", "bytes", "naturalWidth", "naturalHeight", "durationMs"} {
		value := metadata[field]
		if field == "content" && (value == nil || value == "") {
			value = metadata["previewContent"]
		}
		text, valid := conversionFingerprintValue(value)
		if !valid {
			return "", false
		}
		units := utf16.Encode([]rune(text))
		if field == "content" && len(units) > 2048 {
			length := len(units)
			compact := append([]uint16{}, units[:1024]...)
			compact = append(compact, '|')
			compact = append(compact, units[length-1024:]...)
			compact = append(compact, '|')
			units = append(compact, utf16.Encode([]rune(strconv.Itoa(length)))...)
		}
		parts = append(parts, units)
	}
	hash := uint32(2166136261)
	for index, part := range parts {
		if index != 0 {
			hash = (hash ^ uint32('|')) * 16777619
		}
		for _, unit := range part {
			hash = (hash ^ uint32(unit)) * 16777619
		}
	}
	return fmt.Sprintf("v1-%08x", hash), true
}

func conversionFingerprintValue(value any) (string, bool) {
	switch item := value.(type) {
	case nil:
		return "", true
	case string:
		return item, true
	case float64:
		if math.IsNaN(item) || math.IsInf(item, 0) || math.Abs(item) >= 1e21 || (item != 0 && math.Abs(item) < 1e-6) {
			return "", false
		}
		if item == 0 {
			return "", true
		}
		return strconv.FormatFloat(item, 'f', -1, 64), true
	case bool:
		if item {
			return "true", true
		}
		return "", true
	default:
		return "", false
	}
}

package team

import (
	"encoding/json"
	"fmt"
	"math"
	"net/url"
	"strings"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/kernel"
)

type canvasImportDocument struct {
	id         string
	value      map[string]any
	drawings   []canvasImportDocumentDrawing
	drawingIDs map[string]string
}

type canvasImportDocumentDrawing struct {
	id      string
	source  CanvasImportDrawing
	preview string
	render  string
}

type canvasImportProjection struct {
	projects []canvasImportDocument
	assets   []json.RawMessage
	assetIDs []string
}

func projectCanvasImport(prepared *canvasImportPrepared, staged []asset.CanvasImportStageItem) (*canvasImportProjection, error) {
	if len(staged) != len(prepared.files) {
		return nil, canvasImportInvalid("导入资源暂存不完整")
	}
	refs := canvasImportReferences{assets: map[string]string{}, files: map[string]string{}, used: map[string]bool{}}
	for source, index := range prepared.fileKeys {
		refs.files[source] = "resource:" + staged[index].Resource.ID
	}
	projection := &canvasImportProjection{}
	type mediaBinding struct{ kind, key string }
	bindings := map[string]mediaBinding{}
	generatedMediaAssets := map[string]string{}
	for _, document := range prepared.assets {
		id := document["id"].(string)
		refs.assets[id] = kernel.NewID()
		projection.assetIDs = append(projection.assetIDs, refs.assets[id])
		kind, _ := document["kind"].(string)
		if kind == "image" || kind == "audio" || kind == "video" {
			data, _ := document["data"].(map[string]any)
			key, _ := data["storageKey"].(string)
			bindings[id] = mediaBinding{kind: kind, key: key}
			if key != "" && generatedMediaAssets[key] == "" {
				generatedMediaAssets[key] = id
			}
		}
	}
	for _, document := range prepared.assets {
		id := document["id"].(string)
		if document["kind"] == "image" || document["kind"] == "audio" || document["kind"] == "video" {
			data := document["data"].(map[string]any)
			key, _ := data["storageKey"].(string)
			index, ok := prepared.fileKeys[key]
			if !ok {
				return nil, canvasImportInvalid("素材缺少对应媒体资源")
			}
			file := prepared.files[index]
			if file.Kind != document["kind"] || data["mimeType"] != file.MimeType || !canvasImportNumberEquals(data["bytes"], int64(len(file.Data))) {
				return nil, canvasImportInvalid("素材与资源文件不一致")
			}
			if file.Kind == "image" && (!canvasImportNumberEquals(data["width"], int64(file.Width)) || !canvasImportNumberEquals(data["height"], int64(file.Height))) {
				return nil, canvasImportInvalid("图片素材与资源尺寸不一致")
			}
			if file.Kind == "audio" {
				if !canvasImportAudioDurationMatches(data["durationMs"], file) {
					return nil, canvasImportInvalid("音频素材与资源时长不一致")
				}
				data["durationMs"] = json.Number(fmt.Sprint(file.DurationMs))
			}
			locator := "dataUrl"
			if file.Kind == "audio" || file.Kind == "video" {
				locator = "url"
			}
			if !canvasImportMediaLocatorMatches(data[locator], key) {
				return nil, canvasImportInvalid("素材的媒体引用与资源不一致")
			}
			data[locator] = ""
			if file.Kind == "video" {
				data["width"], data["height"] = file.Width, file.Height
				data["durationMs"], data["hasAudio"] = file.DurationMs, file.HasAudio
			}
		}
		delete(document, "teamRevision")
		delete(document, "userId")
		delete(document, "folderId")
		document["id"] = refs.assets[id]
		if _, err := remapCanvasImportValue(document, refs); err != nil {
			return nil, err
		}
		if document["kind"] == "image" || document["kind"] == "audio" || document["kind"] == "video" {
			data, ok := document["data"].(map[string]any)
			if !ok || data["storageKey"] == nil || data["storageKey"] == "" {
				return nil, canvasImportInvalid("素材缺少媒体资源")
			}
			key, _ := data["storageKey"].(string)
			locator := "url"
			if document["kind"] == "image" {
				locator = "dataUrl"
			}
			data[locator] = "/api/team/resources/" + url.PathEscape(strings.TrimPrefix(key, "resource:")) + "/file"
		}
		raw, err := json.Marshal(document)
		if err != nil {
			return nil, err
		}
		projection.assets = append(projection.assets, raw)
	}
	for index, document := range prepared.projects {
		source := prepared.request.Projects[index]
		sourceID := document["id"].(string)
		projectID := kernel.NewID()
		if workspaceID, _ := document["workspaceProjectId"].(string); workspaceID != "" && workspaceID != sourceID {
			return nil, canvasImportInvalid("暂不支持关联项目中的画布")
		}
		delete(document, "projectId")
		delete(document, "workspaceProjectId")
		delete(document, "folderId")
		delete(document, "remoteContentHash")
		delete(document, "userId")
		document["id"] = projectID
		document["revision"] = json.Number("0")
		refs.drawings = map[string]string{}
		drawings := map[string]CanvasImportDrawing{}
		for _, drawing := range source.Drawings {
			if _, exists := drawings[drawing.DrawingID]; exists {
				return nil, canvasImportInvalid("画布绘图身份重复")
			}
			if err := validateCanvasImportDrawing(drawing, prepared); err != nil {
				return nil, err
			}
			drawings[drawing.DrawingID] = drawing
			refs.drawings[drawing.DrawingID] = kernel.NewID()
		}
		nodes := document["nodes"].([]any)
		seenNodes := map[string]bool{}
		nodesByID := map[string]map[string]any{}
		seenDrawings := map[string]bool{}
		for _, rawNode := range nodes {
			node := rawNode.(map[string]any)
			id, _ := node["id"].(string)
			if id == "" || seenNodes[id] {
				return nil, canvasImportInvalid("画布节点身份无效或重复")
			}
			seenNodes[id] = true
			nodesByID[id] = node
			metadata, _ := node["metadata"].(map[string]any)
			switch node["type"] {
			case "image", "audio", "video":
				if metadata == nil {
					return nil, canvasImportInvalid("媒体节点缺少资源")
				}
				key, _ := metadata["storageKey"].(string)
				index, ok := prepared.fileKeys[key]
				if !ok {
					return nil, canvasImportInvalid("媒体节点缺少资源")
				}
				file := prepared.files[index]
				if file.Kind != node["type"] || (metadata["mimeType"] != nil && metadata["mimeType"] != "" && metadata["mimeType"] != file.MimeType) ||
					(metadata["bytes"] != nil && !canvasImportNumberEquals(metadata["bytes"], int64(len(file.Data)))) ||
					!canvasImportMediaLocatorMatches(metadata["content"], key) {
					return nil, canvasImportInvalid("媒体节点与资源文件不一致")
				}
				if file.Kind == "audio" {
					if !canvasImportAudioDurationMatches(metadata["durationMs"], file) {
						return nil, canvasImportInvalid("音频节点与资源时长不一致")
					}
					metadata["durationMs"] = json.Number(fmt.Sprint(file.DurationMs))
				}
				if file.Kind == "image" && ((metadata["naturalWidth"] != nil && !canvasImportNumberEquals(metadata["naturalWidth"], int64(file.Width))) ||
					(metadata["naturalHeight"] != nil && !canvasImportNumberEquals(metadata["naturalHeight"], int64(file.Height))) ||
					!canvasImportMediaLocatorMatches(metadata["previewContent"], key)) {
					return nil, canvasImportInvalid("图片节点与资源不一致")
				}
				id, hasID := metadata["assetId"].(string)
				if !canvasImportEmpty(metadata["assetId"]) && !hasID {
					return nil, canvasImportInvalid("媒体素材身份无效")
				}
				binding, exists := bindings[id]
				if exists && (binding.kind != file.Kind || binding.key != key) {
					return nil, canvasImportInvalid("媒体节点与素材身份不一致")
				}
				if !exists {
					if id != "" && (prepared.hasAssetSidecar || refs.assets[id] != "") {
						return nil, canvasImportInvalid("媒体节点缺少对应素材")
					}
					source := generatedMediaAssets[key]
					if source == "" {
						source = "generated:" + kernel.NewID()
						for refs.assets[source] != "" {
							source = "generated:" + kernel.NewID()
						}
						target := kernel.NewID()
						refs.assets[source] = target
						bindings[source] = mediaBinding{kind: file.Kind, key: key}
						generatedMediaAssets[key] = source
						title, _ := node["title"].(string)
						if strings.TrimSpace(title) == "" {
							title = "导入素材"
						}
						mediaURL := "/api/team/resources/" + url.PathEscape(strings.TrimPrefix(refs.files[key], "resource:")) + "/file"
						data := map[string]any{"storageKey": refs.files[key], "bytes": len(file.Data), "mimeType": file.MimeType}
						if file.Kind == "image" {
							data["dataUrl"], data["width"], data["height"] = mediaURL, file.Width, file.Height
						} else {
							data["url"], data["durationMs"] = mediaURL, file.DurationMs
							if file.Kind == "video" {
								data["width"], data["height"], data["hasAudio"] = file.Width, file.Height, file.HasAudio
							}
						}
						raw, err := json.Marshal(map[string]any{"id": target, "kind": file.Kind, "title": title, "coverUrl": "", "tags": []string{}, "data": data})
						if err != nil {
							return nil, err
						}
						projection.assets = append(projection.assets, raw)
						projection.assetIDs = append(projection.assetIDs, target)
					}
					if id != "" {
						refs.assets[id] = refs.assets[source]
						bindings[id] = bindings[source]
					} else {
						metadata["assetId"] = source
					}
				}
				metadata["content"] = ""
				delete(metadata, "previewContent")
				metadata["mimeType"], metadata["bytes"] = file.MimeType, len(file.Data)
				if file.Kind == "image" || file.Kind == "video" {
					metadata["naturalWidth"], metadata["naturalHeight"] = file.Width, file.Height
				}
				if file.Kind == "video" {
					metadata["durationMs"], metadata["hasAudio"] = file.DurationMs, file.HasAudio
				}
			case "drawing":
				if metadata == nil {
					return nil, canvasImportInvalid("绘图节点无效")
				}
				drawingID, _ := metadata["drawingId"].(string)
				drawing, ok := drawings[drawingID]
				if !ok {
					return nil, canvasImportInvalid("画布缺少对应绘图")
				}
				if !canvasImportNumberEquals(metadata["drawingRevision"], drawing.Revision) || !canvasImportNumberEquals(metadata["drawingShapeCount"], int64(drawing.ShapeCount)) || !canvasImportNumberEquals(metadata["drawingPageCount"], int64(drawing.PageCount)) {
					return nil, canvasImportInvalid("画布绘图版本与文档不一致")
				}
				seenDrawings[drawingID] = true
			}
		}
		if err := validateCanvasImportGroupTree(nodesByID); err != nil {
			return nil, err
		}
		if len(seenDrawings) != len(drawings) {
			return nil, canvasImportInvalid("归档包含未绑定的绘图")
		}
		if edges, ok := document["connections"].([]any); ok {
			seenEdges := map[string]bool{}
			for _, rawEdge := range edges {
				edge, ok := rawEdge.(map[string]any)
				if !ok {
					return nil, canvasImportInvalid("画布连线无效")
				}
				id, _ := edge["id"].(string)
				from, _ := edge["fromNodeId"].(string)
				to, _ := edge["toNodeId"].(string)
				if !canvasImportEmpty(edge["relation"]) || !canvasImportEmpty(edge["storyboardRowId"]) {
					return nil, canvasImportInvalid("暂不支持特殊画布连线")
				}
				if id == "" || seenEdges[id] || !seenNodes[from] || !seenNodes[to] {
					return nil, canvasImportInvalid("画布连线引用无效")
				}
				seenEdges[id] = true
			}
		} else {
			return nil, canvasImportInvalid("画布连线列表无效")
		}
		project := canvasImportDocument{id: projectID, value: document, drawingIDs: refs.drawings}
		for _, drawing := range source.Drawings {
			item := canvasImportDocumentDrawing{id: refs.drawings[drawing.DrawingID], source: drawing}
			if drawing.PreviewKey != "" {
				item.preview = refs.files[drawing.PreviewKey]
				refs.used[drawing.PreviewKey] = true
			}
			if drawing.Render != nil {
				item.render = refs.files[drawing.Render.Key]
				refs.used[drawing.Render.Key] = true
			}
			project.drawings = append(project.drawings, item)
		}
		projection.projects = append(projection.projects, project)
	}
	// Resolve mentions only after every canvas has registered its imported media.
	for _, project := range projection.projects {
		refs.drawings = project.drawingIDs
		if _, err := remapCanvasImportValue(project.value, refs); err != nil {
			return nil, err
		}
		for _, rawNode := range project.value["nodes"].([]any) {
			node := rawNode.(map[string]any)
			if node["type"] != "image" && node["type"] != "audio" && node["type"] != "video" {
				continue
			}
			metadata := node["metadata"].(map[string]any)
			key, _ := metadata["storageKey"].(string)
			metadata["content"] = "/api/team/resources/" + url.PathEscape(strings.TrimPrefix(key, "resource:")) + "/file"
		}
	}
	for key := range refs.files {
		if !refs.used[key] {
			return nil, canvasImportInvalid("归档包含未绑定的资源")
		}
	}
	return projection, nil
}

// Positions in personal archives are canvas coordinates, including for nested nodes.
// Validate each project's parent graph without changing node identities or positions.
func validateCanvasImportGroupTree(nodes map[string]map[string]any) error {
	state := make(map[string]uint8, len(nodes))
	for id := range nodes {
		if state[id] == 2 {
			continue
		}
		path := make([]string, 0)
		current := id
		for current != "" && state[current] != 2 {
			if state[current] == 1 {
				return canvasImportInvalid("画布分组关系存在循环")
			}
			node := nodes[current]
			if node == nil {
				return canvasImportInvalid("画布分组关系无效")
			}
			state[current] = 1
			path = append(path, current)
			parent, ok := node["parentId"].(string)
			if !ok && node["parentId"] != nil {
				return canvasImportInvalid("画布分组关系无效")
			}
			if parent != "" {
				frame := nodes[parent]
				if frame == nil || frame["type"] != "frame" {
					return canvasImportInvalid("画布分组关系无效")
				}
			}
			current = parent
		}
		for _, entry := range path {
			state[entry] = 2
		}
	}
	return nil
}

func canvasImportMediaLocatorMatches(value any, key string) bool {
	if value == nil || value == "" {
		return true
	}
	text, ok := value.(string)
	if !ok {
		return false
	}
	if text == key || strings.HasPrefix(text, "blob:") {
		return true
	}
	if !strings.HasPrefix(key, "resource:") {
		return false
	}
	parsed, err := url.Parse(text)
	if err != nil || parsed.IsAbs() || parsed.Host != "" || parsed.RawQuery != "" || parsed.Fragment != "" {
		return false
	}
	id := strings.TrimPrefix(key, "resource:")
	return parsed.Path == "/api/team/resources/"+id+"/file" || parsed.Path == "/api/resources/"+id+"/file"
}

func canvasImportAudioDurationMatches(value any, file asset.CanvasImportFile) bool {
	if file.MimeType != "audio/mpeg" || value == nil {
		return canvasImportOptionalDurationMatches(value, file.DurationMs)
	}
	number, ok := value.(json.Number)
	if !ok {
		return false
	}
	actual, err := number.Float64()
	return err == nil && actual > 0 && math.Abs(actual-float64(file.DurationMs)) <= 120
}

func canvasImportOptionalDurationMatches(value any, expected int64) bool {
	if value == nil {
		return true
	}
	number, ok := value.(json.Number)
	if !ok {
		return false
	}
	actual, err := number.Float64()
	return err == nil && actual > 0 && math.Abs(actual-float64(expected)) <= 2
}

func canvasImportNumberEquals(value any, expected int64) bool {
	number, ok := value.(json.Number)
	if !ok {
		return false
	}
	actual, err := number.Int64()
	return err == nil && actual == expected
}

func setImportedDrawingSummary(project map[string]any, drawingID string, revision int64, updatedAt string, shapeCount, pageCount int) error {
	nodes, _ := project["nodes"].([]any)
	found := false
	for _, rawNode := range nodes {
		node, _ := rawNode.(map[string]any)
		metadata, _ := node["metadata"].(map[string]any)
		if node["type"] != "drawing" || metadata["drawingId"] != drawingID {
			continue
		}
		metadata["drawingEngine"] = "excalidraw"
		metadata["drawingRevision"] = revision
		metadata["drawingUpdatedAt"] = updatedAt
		metadata["drawingShapeCount"] = shapeCount
		metadata["drawingPageCount"] = pageCount
		found = true
	}
	if !found {
		return fmt.Errorf("导入绘图节点缺失")
	}
	return nil
}

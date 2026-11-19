package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"net/http"
	"regexp"
	"strings"
	"time"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type canvasCopyDrawing struct {
	targetID string
	source   canvas.CanvasDrawingDocument
}

var canvasCopyRuntimeField = regexp.MustCompile(`(?i)^(tasks?|.*taskid|taskstatus|clientoperationid|taskclientoperation.*|operationid|conversationid|sessionid|charge|charges|chargeid|chargestatus|billing|billingstatus|payment|paymentstatus|reservation|reservedpoints|refund|refundstatus)$`)

func canvasCopyConflict(message string) error {
	return kernel.NewAppError(http.StatusConflict, message)
}

func canvasCopySourceChanged(message string) error {
	err := kernel.NewAppError(http.StatusConflict, message)
	err.Reason = "team_canvas_copy_source_changed"
	return err
}

func decodeCanvasCopyObject(raw []byte) (map[string]any, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var value map[string]any
	if err := decoder.Decode(&value); err != nil || value == nil {
		return nil, canvasCopyConflict("源画布文档无效，无法复制")
	}
	return value, nil
}

func canvasCopyNumber(value any, fallback int64) (int64, bool) {
	if value == nil {
		return fallback, true
	}
	number, ok := value.(json.Number)
	if !ok {
		return 0, false
	}
	result, err := number.Int64()
	return result, err == nil
}

func canvasCopyTruthy(value any) bool {
	switch item := value.(type) {
	case nil:
		return false
	case bool:
		return item
	case string:
		return item != ""
	case json.Number:
		return item != "0"
	default:
		return true
	}
}

func prepareCanvasDrawingCopy(tx *gorm.DB, service *canvas.Service, teamID string, request CanvasCopyRequest, targetID string, sourceRaw json.RawMessage) (map[string]any, []canvasCopyDrawing, error) {
	document, err := decodeCanvasCopyObject(sourceRaw)
	if err != nil {
		return nil, nil, err
	}
	nodes, ok := document["nodes"].([]any)
	if !ok {
		return nil, nil, canvasCopyConflict("源画布节点无效，无法复制")
	}
	edges, ok := document["connections"].([]any)
	if !ok {
		return nil, nil, canvasCopyConflict("源画布连线无效，无法复制")
	}
	requested := make(map[string]int64, len(request.Drawings))
	for _, item := range request.Drawings {
		requested[item.DrawingID] = item.Revision
	}
	seenNodes := map[string]bool{}
	drawingIDs := map[string]string{}
	targetDrawingIDs := map[string]bool{}
	var drawings []canvasCopyDrawing
	resourceIDs := map[string]struct{}{}
	drawingResourceIDs := map[string]bool{}
	if err := assets.CollectOwnedDocumentReferences(string(sourceRaw), resourceIDs); err != nil {
		return nil, nil, err
	}
	for _, rawNode := range nodes {
		node, ok := rawNode.(map[string]any)
		if !ok {
			return nil, nil, canvasCopyConflict("源画布节点无效，无法复制")
		}
		id, _ := node["id"].(string)
		kind, _ := node["type"].(string)
		if id == "" || kind == "" || seenNodes[id] {
			return nil, nil, canvasCopyConflict("源画布节点身份无效或重复")
		}
		seenNodes[id] = true
		metadata, validMetadata := node["metadata"].(map[string]any)
		if node["metadata"] != nil && !validMetadata {
			return nil, nil, canvasCopyConflict("源画布节点内容无效")
		}
		drawingID, _ := metadata["drawingId"].(string)
		if kind != "drawing" {
			if drawingID != "" {
				return nil, nil, canvasCopyConflict("源画布包含无法确认的绘图引用")
			}
		} else {
			expected, exists := requested[drawingID]
			revision, validRevision := canvasCopyNumber(metadata["drawingRevision"], 0)
			if drawingID == "" || !exists || !validRevision || revision != expected {
				return nil, nil, canvasCopyConflict("源画布绘图版本尚未确认，请先保存绘图")
			}
			targetDrawingID := drawingIDs[drawingID]
			var source canvas.CanvasDrawingDocument
			if targetDrawingID == "" {
				source, err = service.UserCanvasDrawing(teamID, request.SourceCanvasID, drawingID)
				if err != nil {
					return nil, nil, err
				}
				if source.Revision > expected {
					return nil, nil, canvasCopySourceChanged("源绘图已变化，请先同步画布")
				}
				if source.Revision != expected || source.Engine != "excalidraw" || source.PageCount != 1 || source.ShapeCount < 0 {
					return nil, nil, canvasCopyConflict("源绘图版本无效或无法复制，请先同步画布")
				}
				if source.Render != nil && (source.Render.ResourceID == "" || source.Render.PageID == "" || source.Render.Width < 1 || source.Render.Height < 1 || source.Render.MimeType != "image/png" || source.Render.Background != "white" || (source.Render.StorageKey != "" && source.Render.StorageKey != "resource:"+source.Render.ResourceID)) {
					return nil, nil, canvasCopyConflict("源绘图成品资源无效")
				}
				if err := assets.CollectOwnedDocumentReferences(string(source.Snapshot), resourceIDs); err != nil {
					return nil, nil, err
				}
				for _, resourceID := range []string{source.PreviewResourceID, func() string {
					if source.Render != nil {
						return source.Render.ResourceID
					}
					return ""
				}()} {
					if resourceID != "" {
						resourceIDs[resourceID] = struct{}{}
						drawingResourceIDs[resourceID] = true
					}
				}
				targetDrawingID, err = newCanvasCopyDrawingID(tx, teamID)
				if err != nil {
					return nil, nil, err
				}
				if targetDrawingID == drawingID || targetDrawingIDs[targetDrawingID] {
					return nil, nil, canvasCopyConflict("复制绘图身份冲突，请重新复制")
				}
				targetDrawingIDs[targetDrawingID] = true
				drawingIDs[drawingID] = targetDrawingID
				drawings = append(drawings, canvasCopyDrawing{targetID: targetDrawingID, source: source})
			} else {
				for _, item := range drawings {
					if item.targetID == targetDrawingID {
						source = item.source
						break
					}
				}
			}
			shapes, validShapes := canvasCopyNumber(metadata["drawingShapeCount"], 0)
			pages, validPages := canvasCopyNumber(metadata["drawingPageCount"], 1)
			engine, validEngine := metadata["drawingEngine"].(string)
			if !validShapes || !validPages || shapes != int64(source.ShapeCount) || pages != int64(source.PageCount) || (metadata["drawingEngine"] != nil && (!validEngine || engine != source.Engine)) {
				return nil, nil, canvasCopyConflict("源画布绘图摘要与已保存内容不一致")
			}
			metadata["drawingId"] = targetDrawingID
			metadata["drawingRevision"] = 1
			delete(metadata, "drawingUpdatedAt")
		}
		if err := sanitizeCanvasCopyNode(metadata); err != nil {
			return nil, nil, err
		}
	}
	if len(drawingIDs) != len(requested) {
		return nil, nil, canvasCopyConflict("源画布绘图清单已变化，请重新加载")
	}
	seenEdges := map[string]bool{}
	for _, rawEdge := range edges {
		edge, ok := rawEdge.(map[string]any)
		if !ok {
			return nil, nil, canvasCopyConflict("源画布连线无效")
		}
		id, _ := edge["id"].(string)
		from, _ := edge["fromNodeId"].(string)
		to, _ := edge["toNodeId"].(string)
		if id == "" || seenEdges[id] || !seenNodes[from] || !seenNodes[to] {
			return nil, nil, canvasCopyConflict("源画布连线引用无效")
		}
		seenEdges[id] = true
	}
	resources, err := repository.New(tx).ResourcesForUserIDs(teamID, assets.SortedIDs(resourceIDs))
	if err != nil {
		return nil, nil, err
	}
	if len(resources) != len(resourceIDs) {
		return nil, nil, canvasCopyConflict("源画布或绘图引用的团队资源不存在")
	}
	for _, resource := range resources {
		if resource.Status != model.ResourceStatusReady {
			return nil, nil, canvasCopyConflict("源画布或绘图引用的团队资源尚未就绪")
		}
		if drawingResourceIDs[resource.ID] && resource.Kind != "image" {
			return nil, nil, canvasCopyConflict("源绘图预览或成品不是图片资源")
		}
	}
	if err := copyCanvasSessions(document); err != nil {
		return nil, nil, err
	}
	document["id"] = targetID
	title, _ := document["title"].(string)
	if strings.TrimSpace(title) == "" {
		title = "未命名画布"
	}
	document["title"] = strings.TrimSpace(title) + " 副本"
	if title, ok := document["canvasTitle"].(string); ok && title != "" {
		document["canvasTitle"] = strings.TrimSpace(title) + " 副本"
	}
	document["revision"] = 0
	document["teamCanvasCopy"] = map[string]any{"sourceId": request.SourceCanvasID, "sourceRevision": request.SourceRevision, "id": targetID}
	for _, key := range []string{"projectId", "folderId", "workspaceProjectId", "remoteContentHash", "createdAt", "updatedAt", "viewport"} {
		delete(document, key)
	}
	if err := checkCanvasCopyRuntime(document, nil); err != nil {
		return nil, nil, err
	}
	return document, drawings, nil
}

func newCanvasCopyDrawingID(tx *gorm.DB, teamID string) (string, error) {
	id := "drawing-" + kernel.NewID()
	var count int64
	if err := tx.Unscoped().Model(&model.CanvasDrawing{}).Where("user_id = ? AND drawing_id = ?", teamID, id).Count(&count).Error; err != nil {
		return "", err
	}
	if count != 0 {
		return "", canvasCopyConflict("复制绘图身份冲突，请重新复制")
	}
	return id, nil
}

func sanitizeCanvasCopyNode(metadata map[string]any) error {
	if metadata == nil {
		return nil
	}
	conversion, _ := metadata["mediaConversion"].(map[string]any)
	if canvasCopyTruthy(metadata["videoDraftTaskId"]) || metadata["videoEditOperation"] == "draft_to_final" || canvasCopyTruthy(metadata["fileUpload"]) || conversion["status"] == "processing" {
		return canvasCopyConflict("画布包含未完成的上传或生成引用，请先处理后重试")
	}
	hadTask := canvasCopyTruthy(metadata["taskId"]) || canvasCopyTruthy(metadata["taskClientOperationId"]) || canvasCopyTruthy(metadata["generationSubmissionState"]) || canvasCopyTruthy(metadata["agentGenerationContinuation"])
	removed := map[string]bool{"generationSubmissionState": true, "generationFailure": true, "generationEffectKeys": true, "generationBatches": true, "upscaleBatch": true, "retryOf": true, "retryOutcome": true, "retryInputHash": true, "attemptGroupId": true, "agentGenerationContinuation": true, "sessionId": true, "processingLabel": true, "failedPromptFingerprint": true, "failedInputFingerprint": true, "lastGenerationRequestFingerprint": true, "generationPreflightError": true}
	for key := range metadata {
		if strings.HasPrefix(strings.ToLower(key), "task") || removed[key] {
			delete(metadata, key)
		}
	}
	if workflow, ok := metadata["reusableWorkflow"].(map[string]any); ok {
		for _, key := range []string{"run", "intent", "error", "runApplied"} {
			delete(workflow, key)
		}
	}
	if slot, ok := metadata["workflowSlot"].(map[string]any); ok {
		delete(slot, "status")
		delete(slot, "error")
	}
	if metadata["status"] == "loading" || (hadTask && metadata["status"] == "error") {
		metadata["status"] = "idle"
		if canvasCopyTruthy(metadata["content"]) || canvasCopyTruthy(metadata["storageKey"]) {
			metadata["status"] = "success"
		}
		for _, key := range []string{"errorDetails", "generationErrorCode", "generationErrorSummary", "generationProviderCode"} {
			delete(metadata, key)
		}
	}
	return nil
}

func copyCanvasSessions(document map[string]any) error {
	value := document["chatSessions"]
	if value == nil {
		document["chatSessions"] = []any{}
		document["activeChatId"] = nil
		return nil
	}
	sessions, ok := value.([]any)
	if !ok {
		return canvasCopyConflict("源画布会话无效")
	}
	ids := map[string]string{}
	for _, raw := range sessions {
		session, ok := raw.(map[string]any)
		if !ok {
			return canvasCopyConflict("源画布会话无效")
		}
		id, _ := session["id"].(string)
		messages, valid := session["messages"].([]any)
		if id == "" || ids[id] != "" || !valid {
			return canvasCopyConflict("源画布会话身份无效")
		}
		ids[id] = "team-chat-" + kernel.NewID()
		session["id"] = ids[id]
		for _, rawMessage := range messages {
			message, ok := rawMessage.(map[string]any)
			if !ok {
				return canvasCopyConflict("源画布会话内容无效")
			}
			message["id"] = "team-message-" + kernel.NewID()
		}
		delete(session, "pendingBackendSession")
		delete(session, "generationEffectKeys")
	}
	active, _ := document["activeChatId"].(string)
	if active == "" {
		document["activeChatId"] = nil
	} else if ids[active] == "" {
		return canvasCopyConflict("源画布会话引用无效")
	} else {
		document["activeChatId"] = ids[active]
	}
	return nil
}

func checkCanvasCopyRuntime(value any, path []string) error {
	switch item := value.(type) {
	case []any:
		for _, child := range item {
			if err := checkCanvasCopyRuntime(child, path); err != nil {
				return err
			}
		}
	case map[string]any:
		for key, child := range item {
			staticOperation := key == "operationId" && strings.Join(path, ".") == "nodes.metadata.reusableWorkflow.definition.nodes"
			if child != nil && !staticOperation && canvasCopyRuntimeField.MatchString(key) {
				return canvasCopyConflict("画布包含无法安全复制的任务或扣费状态")
			}
			if err := checkCanvasCopyRuntime(child, append(path, key)); err != nil {
				return err
			}
		}
	}
	return nil
}

func updateCanvasCopyDrawingSummary(document map[string]any, drawingID string, saved canvas.CanvasDrawingDocument) error {
	nodes, _ := document["nodes"].([]any)
	found := false
	for _, raw := range nodes {
		node, _ := raw.(map[string]any)
		metadata, _ := node["metadata"].(map[string]any)
		if node["type"] != "drawing" || metadata["drawingId"] != drawingID {
			continue
		}
		metadata["drawingEngine"] = saved.Engine
		metadata["drawingRevision"] = saved.Revision
		metadata["drawingUpdatedAt"] = saved.UpdatedAt.UTC().Format(time.RFC3339Nano)
		metadata["drawingShapeCount"] = saved.ShapeCount
		metadata["drawingPageCount"] = saved.PageCount
		found = true
	}
	if !found {
		return canvasCopyConflict("复制绘图节点缺失")
	}
	return nil
}

func canonicalCanvasCopyJSON(raw []byte) ([]byte, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var value any
	if err := decoder.Decode(&value); err != nil {
		return nil, err
	}
	return json.Marshal(value)
}

func canvasCopyJSONHash(raw []byte) (string, error) {
	canonical, err := canonicalCanvasCopyJSON(raw)
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(canonical)
	return hex.EncodeToString(digest[:]), nil
}

func sameCanvasCopyJSON(a, b []byte) bool {
	left, leftErr := canonicalCanvasCopyJSON(a)
	right, rightErr := canonicalCanvasCopyJSON(b)
	return leftErr == nil && rightErr == nil && bytes.Equal(left, right)
}

func sameCanvasCopyValue(a, b any) bool {
	left, leftErr := json.Marshal(a)
	right, rightErr := json.Marshal(b)
	return leftErr == nil && rightErr == nil && sameCanvasCopyJSON(left, right)
}

func verifyCanvasCopyDocument(expected map[string]any, raw json.RawMessage) error {
	actual, err := decodeCanvasCopyObject(raw)
	if err != nil {
		return err
	}
	for key, value := range expected {
		if key == "revision" || key == "createdAt" || key == "updatedAt" || key == "viewport" {
			continue
		}
		if !sameCanvasCopyValue(value, actual[key]) {
			return canvasCopyConflict(fmt.Sprintf("复制画布的 %s 内容不一致", key))
		}
	}
	return nil
}

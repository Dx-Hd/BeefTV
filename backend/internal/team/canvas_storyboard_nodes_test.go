package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamStoryboardConnectedNodesContentAndRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var body struct {
			Messages []struct {
				Content string `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil || len(body.Messages) != 1 {
			t.Errorf("invalid fake request: %v", err)
			return
		}
		for _, value := range []string{"@图片1", "@视频1", "@音频1", "@绘图1", "@角色1", `"label":"图片1"`, `"label":"绘图1"`, `"label":"角色1"`, "模型不可读取媒体内容", "勇敢的主角"} {
			if !strings.Contains(body.Messages[0].Content, value) {
				t.Errorf("missing reference %q", value)
			}
		}
		for _, value := range []string{"fixture-image-content", "fixture-video-content", "fixture-audio-content", "resource:", "snapshot-secret"} {
			if strings.Contains(body.Messages[0].Content, value) {
				t.Errorf("unexpected media data in prompt")
			}
		}
		w.Header().Set("Content-Type", "application/json")
		result := `{"title":"合成","rows":[{"durationSeconds":5,"plotDescription":"虚构镜头","assetBindings":[{"nodeId":"draw","role":"style","priority":20}]}]}`
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": result}}}})
	}))
	t.Cleanup(upstream.Close)
	members, db, group, owner := fixture(t)
	_, invitation, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invitation, "nodes-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	store := func(kind, mime, data string) *model.Resource {
		t.Helper()
		item, _, err := local.ResourceService().Store(group.ID, kind, "fixture-"+kind, mime, int64(len(data)), 1, 1, 0, strings.NewReader(data), nil)
		if err != nil {
			t.Fatal(err)
		}
		return item
	}
	image := store("image", "image/png", "fixture-image-content")
	video := store("video", "video/mp4", "fixture-video-content")
	audio := store("audio", "audio/mpeg", "fixture-audio-content")
	character := model.Asset{ID: "character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "character-v1", Title: "阿甲", PayloadJSON: `{"id":"character","kind":"entity","title":"阿甲"}`}
	version := model.AssetVersion{ID: "character-v1", AssetID: character.ID, Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"勇敢的主角"}`}
	if err := db.Create(&character).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&version).Error; err != nil {
		t.Fatal(err)
	}
	representation := model.AssetRepresentation{ID: "char-cover", AssetVersionID: version.ID, ResourceID: image.ID, MediaType: "image", Role: "primary"}
	if err := db.Create(&representation).Error; err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	for _, resource := range []*model.Resource{image, video, audio} {
		data := map[string]any{"storageKey": "resource:" + resource.ID, "mimeType": resource.MimeType, "bytes": resource.Size, "width": 1, "height": 1}
		if resource.Kind == "image" {
			data["dataUrl"] = "/api/resources/" + resource.ID + "/file"
		} else {
			data["url"] = "/api/resources/" + resource.ID + "/file"
		}
		raw, _ := json.Marshal(map[string]any{"id": "asset-" + resource.Kind, "kind": resource.Kind, "title": resource.Kind, "coverUrl": "", "tags": []string{}, "data": data})
		if _, err := workspace.CreateAsset(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	nodes := []any{
		map[string]any{"id": "script", "type": "script", "metadata": map[string]any{"model": "fixture::model", "composerContent": "剧情 @图片1 @视频1 @音频1 @绘图1 @角色1 @[node:image]", "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}}}},
		map[string]any{"id": "style", "type": "text", "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "动画"}},
		map[string]any{"id": "image", "type": "image", "title": "雨伞", "metadata": map[string]any{"assetId": "asset-image", "storageKey": "resource:" + image.ID, "content": "/api/resources/" + image.ID + "/file", "prompt": "红色雨伞"}},
		map[string]any{"id": "video", "type": "video", "title": "短片", "metadata": map[string]any{"assetId": "asset-video", "storageKey": "resource:" + video.ID, "content": "/api/resources/" + video.ID + "/file", "prompt": "雨中行走"}},
		map[string]any{"id": "audio", "type": "audio", "title": "声音", "metadata": map[string]any{"assetId": "asset-audio", "storageKey": "resource:" + audio.ID, "content": "/api/resources/" + audio.ID + "/file", "prompt": "轻柔雨声"}},
		map[string]any{"id": "draw", "type": "drawing", "title": "场景草图", "metadata": map[string]any{"drawingId": "drawing", "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}},
		map[string]any{"id": "person", "type": "image", "title": "阿甲", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": character.ID, "characterVersionId": version.ID, "characterVersionPolicy": "current", "characterName": "阿甲", "characterCoverUrl": "/api/resources/" + image.ID + "/file", "characterDefinition": map[string]any{"role": "勇敢的主角"}}},
	}
	edges := []any{}
	for _, id := range []string{"image", "video", "audio", "draw", "person"} {
		edges = append(edges, map[string]any{"id": "edge-" + id, "fromNodeId": id, "toNodeId": "script"})
	}
	document, _ := json.Marshal(map[string]any{"id": "nodes-canvas", "revision": 0, "title": "合成", "nodes": nodes, "connections": edges})
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	drawing := json.RawMessage(`{"drawingId":"drawing","revision":0,"engine":"excalidraw","snapshot":{"elements":[{"id":"snapshot-secret"}]},"shapeCount":1,"pageCount":1}`)
	if _, err := workspace.SaveDrawing(token, "nodes-canvas", "drawing", drawing); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "nodes-fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	quoteFor := func() StoryboardGenerationQuote {
		t.Helper()
		q, err := generator.QuoteStoryboard(token, "nodes-canvas", "script", "fixture::model", 100)
		if err != nil {
			t.Fatal(err)
		}
		return q
	}
	requestFor := func(op string, q StoryboardGenerationQuote) StoryboardGenerationRequest {
		return StoryboardGenerationRequest{OperationID: op, CanvasID: q.CanvasID, NodeID: q.NodeID, ModelKey: q.Pricing.ModelKey, CanvasRevision: q.CanvasRevision, ContextHash: q.ContextHash, RowsHash: q.RowsHash, ConfigRevision: q.ConfigRevision, RateRevision: q.Pricing.RateRevision, MaxOutputTokens: q.Pricing.MaxOutputTokens, ConfirmedPoints: q.Pricing.Points, Confirmation: q.Confirmation, Confirmed: true}
	}
	for _, target := range []struct {
		table            any
		where            string
		args             []any
		column, original string
	}{
		{&model.Resource{}, "id = ?", []any{image.ID}, "user_id", group.ID},
		{&model.Asset{}, "id = ?", []any{"asset-image"}, "user_id", group.ID},
		{&model.Asset{}, "id = ?", []any{character.ID}, "user_id", group.ID},
		{&model.AssetRepresentation{}, "id = ?", []any{representation.ID}, "resource_id", image.ID},
		{&model.CanvasDrawing{}, "user_id = ? AND canvas_id = ? AND drawing_id = ?", []any{group.ID, "nodes-canvas", "drawing"}, "canvas_id", "nodes-canvas"},
	} {
		if err := db.Model(target.table).Where(target.where, target.args...).UpdateColumn(target.column, "foreign-scope").Error; err != nil {
			t.Fatal(err)
		}
		if _, err := generator.QuoteStoryboard(token, "nodes-canvas", "script", "fixture::model", 100); err == nil {
			t.Fatalf("accepted foreign %s", target.column)
		}
		if target.column == "canvas_id" {
			target.args[1] = "foreign-scope"
		}
		if err := db.Model(target.table).Where(target.where, target.args...).UpdateColumn(target.column, target.original).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", image.ID).UpdateColumn("size", (512<<20)+1).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := generator.QuoteStoryboard(token, "nodes-canvas", "script", "fixture::model", 100); err == nil || !strings.Contains(err.Error(), "512 MiB") {
		t.Fatalf("oversized resource accepted: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", image.ID).UpdateColumn("size", image.Size).Error; err != nil {
		t.Fatal(err)
	}
	quote := quoteFor()
	changedBytes := strings.Repeat("x", len("fixture-image-content"))
	if _, err := local.ResourceService().WriteObject(image, "", strings.NewReader(changedBytes)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, requestFor("stale-bytes", quote)); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed bytes accepted: %v", err)
	}
	if _, err := local.ResourceService().WriteObject(image, "", strings.NewReader("fixture-image-content")); err != nil {
		t.Fatal(err)
	}
	quote = quoteFor()
	originalSnapshot := `{"elements":[{"id":"snapshot-secret"}]}`
	changedSnapshot := `{"elements":[{"id":"changed"}]}`
	if err := db.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND drawing_id = ?", group.ID, "nodes-canvas", "drawing").UpdateColumn("snapshot_json", changedSnapshot).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, requestFor("stale-drawing", quote)); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed drawing accepted: %v", err)
	}
	if err := db.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND drawing_id = ?", group.ID, "nodes-canvas", "drawing").UpdateColumn("snapshot_json", originalSnapshot).Error; err != nil {
		t.Fatal(err)
	}
	quote = quoteFor()
	if err := db.Model(&model.AssetVersion{}).Where("id = ?", version.ID).UpdateColumn("definition_json", `{"role":"不一致"}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, requestFor("stale-character", quote)); err == nil {
		t.Fatal("changed character accepted")
	}
	if err := db.Model(&model.AssetVersion{}).Where("id = ?", version.ID).UpdateColumn("definition_json", version.DefinitionJSON).Error; err != nil {
		t.Fatal(err)
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 30 {
		t.Fatalf("stale references charged: %+v %v", account, err)
	}
	quote = quoteFor()
	request := requestFor("nodes-first", quote)
	receipt, _, err := generator.SubmitStoryboard(token, request)
	if err != nil {
		t.Fatal(err)
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	status := waitStoryboardStatus(t, generator, token, request.OperationID)
	if !status.ResultAvailable || calls.Load() != 1 {
		t.Fatalf("result: %+v calls=%d", status, calls.Load())
	}
	applied, _, err := generator.ApplyStoryboard(token, request.OperationID, quote.CanvasRevision)
	if err != nil {
		t.Fatalf("apply: %v", err)
	}
	canvas, err := workspace.Canvas(token, "nodes-canvas")
	if err != nil || !bytes.Contains(canvas, []byte(`"nodeId":"draw"`)) {
		t.Fatalf("verified drawing binding missing: %v", err)
	}
	quote = quoteFor()
	request = requestFor("nodes-second", quote)
	receipt2, _, err := generator.SubmitStoryboard(token, request)
	if err != nil {
		t.Fatal(err)
	}
	status = waitStoryboardStatus(t, generator, token, request.OperationID)
	if !status.ResultAvailable || calls.Load() != 2 {
		t.Fatalf("second result: %+v calls=%d", status, calls.Load())
	}
	if err := db.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND drawing_id = ?", group.ID, "nodes-canvas", "drawing").UpdateColumn("snapshot_json", changedSnapshot).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.ApplyStoryboard(token, request.OperationID, applied.AppliedRevision); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed drawing applied: %v", err)
	}
	status, err = generator.StoryboardByOperation(token, request.OperationID)
	if err != nil || !status.ResultAvailable || !strings.Contains(status.ResultText, "虚构镜头") {
		t.Fatalf("lost result: %+v %v", status, err)
	}
	replayed, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || !replay || replayed.TaskID != receipt2.TaskID || calls.Load() != 2 {
		t.Fatalf("duplicate replay: %+v %t %v", replayed, replay, err)
	}
	account, err = members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 16 {
		t.Fatalf("wrong balance: %+v %v", account, err)
	}
	if receipt.TaskID == receipt2.TaskID {
		t.Fatal(fmt.Errorf("different operations shared a task"))
	}
}

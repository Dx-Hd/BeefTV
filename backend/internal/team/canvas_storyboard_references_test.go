package team

import (
	"context"
	"encoding/json"
	"errors"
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

func TestTeamStoryboardLibraryReferencesFreezeAndRecover(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	var unknown atomic.Bool
	prompts := make(chan string, 2)
	fake := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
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
		prompts <- body.Messages[0].Content
		w.Header().Set("Content-Type", "application/json")
		if unknown.Load() {
			_, _ = w.Write([]byte(`{"unexpected":true}`))
			return
		}
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": `{"title":"合成","rows":[{"durationSeconds":5,"plotDescription":"冻结结果"}]}`}}}})
	}))
	t.Cleanup(fake.Close)
	service, db, group, owner := fixture(t)
	join := func(teamID, login string, role string) string {
		t.Helper()
		_, invitation, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := service.Join(invitation, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	token := join(group.ID, "reference-editor", RoleEditor)
	otherToken := join(group.ID, "reference-other", RoleEditor)
	viewerToken := join(group.ID, "reference-viewer", RoleViewer)
	foreign, err := service.Create(owner.WorkspaceID, "其他测试团队")
	if err != nil {
		t.Fatal(err)
	}
	foreignToken := join(foreign.ID, "reference-foreign", RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": fake.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	if _, err := workspace.CreateAsset(token, json.RawMessage(`{"id":"ref-text","kind":"text","title":"设定","coverUrl":"","data":{"content":"原始合成设定"},"tags":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateAsset(foreignToken, json.RawMessage(`{"id":"foreign-text","kind":"text","title":"其他团队","coverUrl":"","data":{"content":"不可读取"},"tags":[]}`)); err != nil {
		t.Fatal(err)
	}
	resource := model.Resource{ID: "fixture-picture", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Size: 10, ETag: "one"}
	if err := db.Create(&resource).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateAsset(token, json.RawMessage(`{"id":"ref-image","kind":"image","title":"雨伞","coverUrl":"","note":"红色道具","tags":["道具"],"data":{"storageKey":"resource:fixture-picture","dataUrl":"fixture-private-locator","width":1,"height":1,"bytes":10,"mimeType":"image/png"}}`)); err != nil {
		t.Fatal(err)
	}
	for _, raw := range []json.RawMessage{
		json.RawMessage(`{"id":"nested-text","kind":"text","title":"嵌套","coverUrl":"","tags":[],"data":{"content":"@[asset:foreign-text]"}}`),
		json.RawMessage(`{"id":"archived-text","kind":"text","title":"归档","status":"archived","coverUrl":"","tags":[],"data":{"content":"归档正文"}}`),
	} {
		if _, err := workspace.CreateAsset(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	foreignResource := model.Resource{ID: "foreign-picture", UserID: foreign.ID, Kind: "image", Status: model.ResourceStatusReady, MimeType: "image/png", Size: 10}
	if err := db.Create(&foreignResource).Error; err != nil {
		t.Fatal(err)
	}
	forged := model.Asset{ID: "forged-image", UserID: group.ID, Kind: "image", PayloadJSON: `{"id":"forged-image","kind":"image","title":"伪造","coverUrl":"","tags":[],"data":{"storageKey":"resource:foreign-picture","mimeType":"image/png"}}`}
	if err := db.Create(&forged).Error; err != nil {
		t.Fatal(err)
	}
	canvas := func(id, prompt string) {
		t.Helper()
		raw, _ := json.Marshal(map[string]any{"id": id, "revision": 0, "title": "测试画布", "nodes": []any{
			map[string]any{"id": "script", "type": "script", "metadata": map[string]any{"model": "fixture::model", "composerContent": prompt, "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}}}},
			map[string]any{"id": "style", "type": "text", "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "动画"}},
		}, "connections": []any{}})
		if _, err := workspace.CreateCanvas(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	canvas("reference-canvas", "合成剧情 @[asset:ref-text] @[asset:ref-image]")
	for _, id := range []string{"foreign-text", "nested-text", "archived-text", "forged-image", "missing-text"} {
		canvas("invalid-"+id, "合成剧情 @[asset:"+id+"]")
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "reference-fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	for _, id := range []string{"foreign-text", "nested-text", "archived-text", "forged-image", "missing-text"} {
		if _, err := generator.QuoteStoryboard(token, "invalid-"+id, "script", "fixture::model", 100); err == nil {
			t.Fatalf("accepted invalid reference %s", id)
		}
	}
	if _, err := generator.QuoteStoryboard(viewerToken, "reference-canvas", "script", "fixture::model", 100); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quote: %v", err)
	}
	quote, err := generator.QuoteStoryboard(token, "reference-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	requestFor := func(id string, q StoryboardGenerationQuote) StoryboardGenerationRequest {
		return StoryboardGenerationRequest{OperationID: id, CanvasID: q.CanvasID, NodeID: q.NodeID, ModelKey: q.Pricing.ModelKey, CanvasRevision: q.CanvasRevision, ContextHash: q.ContextHash, RowsHash: q.RowsHash, ConfigRevision: q.ConfigRevision, RateRevision: q.Pricing.RateRevision, MaxOutputTokens: q.Pricing.MaxOutputTokens, ConfirmedPoints: q.Pricing.Points, Confirmation: q.Confirmation, Confirmed: true}
	}
	request := requestFor("reference-op", quote)
	if _, _, err := generator.SubmitStoryboard(otherToken, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("other member used quote: %v", err)
	}
	if err := db.Model(&model.Resource{}).Where("id = ?", resource.ID).Update("e_tag", "two").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed media accepted: %v", err)
	}
	quote, err = generator.QuoteStoryboard(token, "reference-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	request = requestFor("reference-op", quote)
	asset, err := workspace.Asset(token, "ref-text")
	if err != nil {
		t.Fatal(err)
	}
	var current struct {
		Revision string `json:"teamRevision"`
	}
	if json.Unmarshal(asset, &current) != nil {
		t.Fatal("bad fixture asset")
	}
	changed := "更新后的合成设定"
	updated, err := workspace.EditAsset(token, "ref-text", current.Revision, "设定", &changed)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed text accepted: %v", err)
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 30 {
		t.Fatalf("stale quote charged: %+v %v", account, err)
	}
	quote, err = generator.QuoteStoryboard(token, "reference-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	request = requestFor("reference-op", quote)
	receipt, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || replay {
		t.Fatalf("submit: %+v %t %v", receipt, replay, err)
	}
	if _, _, err := generator.SubmitStoryboard(otherToken, request); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("member replay: %v", err)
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
	prompt := <-prompts
	if !strings.Contains(prompt, changed) || !strings.Contains(prompt, "红色道具") || !strings.Contains(prompt, "模型不可读取媒体内容") || strings.Contains(prompt, "fixture-private-locator") || strings.Contains(prompt, "resource:fixture-picture") {
		t.Fatalf("invalid frozen prompt: %s", prompt)
	}
	if json.Unmarshal(updated, &current) != nil {
		t.Fatal("bad updated asset")
	}
	later := "生成之后的修改"
	if _, err := workspace.EditAsset(token, "ref-text", current.Revision, "设定", &later); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.ApplyStoryboard(token, request.OperationID, quote.CanvasRevision); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("applied after asset edit: %v", err)
	}
	status, err = generator.StoryboardByOperation(token, request.OperationID)
	if err != nil || !status.ResultAvailable || !strings.Contains(status.ResultText, "冻结结果") {
		t.Fatalf("original result lost: %+v %v", status, err)
	}
	recovered, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || !replay || recovered.TaskID != receipt.TaskID || calls.Load() != 1 {
		t.Fatalf("replay: %+v %t %v", recovered, replay, err)
	}
	unknown.Store(true)
	quote, err = generator.QuoteStoryboard(token, "reference-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	uncertain := requestFor("reference-unknown", quote)
	unknownReceipt, _, err := generator.SubmitStoryboard(token, uncertain)
	if err != nil {
		t.Fatal(err)
	}
	status = waitStoryboardStatus(t, generator, token, uncertain.OperationID)
	if status.RecoveryState != model.TeamTextUnknown || status.Receipt.Status != "reserved" || calls.Load() != 2 {
		t.Fatalf("unknown: %+v calls=%d", status, calls.Load())
	}
	recovered, replay, err = generator.SubmitStoryboard(token, uncertain)
	if err != nil || !replay || recovered.TaskID != unknownReceipt.TaskID || calls.Load() != 2 {
		t.Fatalf("unknown replay: %+v %t %v", recovered, replay, err)
	}
	uncertain.OperationID = "reference-new-after-unknown"
	if _, _, err := generator.SubmitStoryboard(token, uncertain); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("new unknown operation: %v", err)
	}
	account, err = service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 16 {
		t.Fatalf("unexpected balance: %+v %v", account, err)
	}
}

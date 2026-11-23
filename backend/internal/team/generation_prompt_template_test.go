package team

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/prompts"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamStoryboardImageTemplateQuoteSubmitAndReplay(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	requests := make(chan map[string]any, 8)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			http.NotFound(w, r)
			return
		}
		var request map[string]any
		if json.NewDecoder(r.Body).Decode(&request) != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- request
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	service, db, team, owner := fixture(t)
	_, invitation, err := service.Invite(team.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invitation, "template-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	application := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = application.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "test-only", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := application.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, application.CanvasService(), application.ResourceService(), application)
	for _, canvasID := range []string{"template-single", "template-batch"} {
		doc := map[string]any{"id": canvasID, "revision": 0, "title": "合成画布", "nodes": []any{map[string]any{"id": "frame", "type": "image", "title": "首帧", "position": map[string]any{"x": 0, "y": 0}, "metadata": map[string]any{"model": "fixture::image", "prompt": "画面草稿", "size": "1024x1024", "quality": "standard", "count": "1", "promptTemplateOperation": prompts.OperationStoryboardFirstFrame, "promptTemplateVariables": map[string]string{"项目视觉": "手绘动画", "首帧构图": "红伞", "表演起始状态": "站立", "负面要求": "无文字"}}}}, "connections": []any{}}
		raw, _ := json.Marshal(doc)
		if _, err := workspace.CreateCanvas(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(team.ID, owner, "template-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	first := model.PromptTemplate{ID: "synthetic-template", Operation: prompts.OperationStoryboardFirstFrame, Name: "测试模板", Version: 99, Content: "视觉 {{项目视觉}}，构图 {{首帧构图}}，状态 {{表演起始状态}}，禁用 {{负面要求}}", OutputType: "text", Enabled: true}
	if err := db.Create(&first).Error; err != nil {
		t.Fatal(err)
	}
	other := model.UserPromptCustomization{ID: "other-preference", UserID: "other-team", Operation: prompts.OperationStoryboardFirstFrame, Mode: "append", Content: "不属于当前团队"}
	if err := db.Create(&other).Error; err != nil {
		t.Fatal(err)
	}
	generation := NewGeneration(db, application, application.TaskService())
	quote, err := generation.Quote(token, "template-single", "frame")
	if err != nil || quote.PromptFingerprint == "" || !strings.Contains(quote.EffectivePrompt, "红伞") || strings.Contains(quote.EffectivePrompt, "不属于当前团队") {
		t.Fatalf("template quote: %+v %v", quote, err)
	}
	request := GenerationRequest{OperationID: "single-template", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, PromptFingerprint: quote.PromptFingerprint}
	missing := request
	missing.PromptFingerprint = ""
	if _, _, err := generation.Submit(token, missing); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("missing template fingerprint accepted: %v", err)
	}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", "改动 {{首帧构图}}").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generation.Submit(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed template accepted: %v", err)
	}
	var charges int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", team.ID).Count(&charges).Error; err != nil || charges != 0 {
		t.Fatalf("stale quote charged: %d %v", charges, err)
	}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", first.Content).Error; err != nil {
		t.Fatal(err)
	}
	charge, replayed, err := generation.Submit(token, request)
	if err != nil || replayed {
		t.Fatalf("submit: %+v %v", charge, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Prompt   string         `json:"prompt"`
		Metadata map[string]any `json:"metadata"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != quote.EffectivePrompt || input.Metadata["promptTemplateOperation"] != nil {
		t.Fatalf("task did not freeze compiled prompt: %+v %v", input, err)
	}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", "模板之后再次变更").Error; err != nil {
		t.Fatal(err)
	}
	duplicate, replayed, err := generation.Submit(token, request)
	if err != nil || !replayed || duplicate.ID != charge.ID {
		t.Fatalf("replay changed original operation: %+v %v", duplicate, err)
	}
	application.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = application.StopWorker(ctx)
	})
	select {
	case sent := <-requests:
		if sent["prompt"] != quote.EffectivePrompt {
			t.Fatalf("worker sent a different prompt: %+v", sent)
		}
	case <-time.After(12 * time.Second):
		var current model.Task
		_ = db.First(&current, "id = ?", charge.TaskID).Error
		t.Fatalf("worker did not send the frozen prompt: status=%s stage=%s error=%s", current.Status, current.Stage, current.Error)
	}

	batchQuote, err := generation.QuoteBatch(token, "template-batch", []GenerationBatchItem{{NodeID: "frame", Count: 2}})
	if err != nil || len(batchQuote.Items) != 1 || batchQuote.Items[0].Quote.PromptFingerprint == "" {
		t.Fatalf("batch quote: %+v %v", batchQuote, err)
	}
	item := batchQuote.Items[0]
	batchRequest := GenerationBatchRequest{OperationID: "batch-template", CanvasID: batchQuote.CanvasID, CanvasRevision: batchQuote.CanvasRevision, Items: []GenerationBatchItem{{NodeID: "frame", Count: 2, ConfigRevision: item.Quote.ConfigRevision, RateRevision: item.Quote.Pricing.RateRevision, PromptFingerprint: item.Quote.PromptFingerprint}}}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", "批量报价之后改变").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(token, batchRequest); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed batch template accepted: %v", err)
	}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", "模板之后再次变更").Error; err != nil {
		t.Fatal(err)
	}
	batch, err := generation.SubmitBatch(token, batchRequest)
	if err != nil || batch.Replayed || len(batch.Charges) != 2 {
		t.Fatalf("batch submit: %+v %v", batch, err)
	}
	for _, charged := range batch.Charges {
		task = model.Task{}
		input.Metadata = nil
		if err := db.First(&task, "id = ?", charged.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != item.Quote.EffectivePrompt || input.Metadata["promptTemplateOperation"] != nil {
			t.Fatalf("batch task did not freeze prompt: %+v %v", input, err)
		}
	}
	if err := db.Model(&model.PromptTemplate{}).Where("id = ?", first.ID).Update("content", "另一版本").Error; err != nil {
		t.Fatal(err)
	}
	replayedBatch, err := generation.SubmitBatch(token, batchRequest)
	if err != nil || !replayedBatch.Replayed || len(replayedBatch.Charges) != 2 || replayedBatch.Charges[0].ID != batch.Charges[0].ID {
		t.Fatalf("batch replay: %+v %v", replayedBatch, err)
	}
}

func TestTeamStoryboardVideoUsesAuthoredPromptAndRejectsUnsupportedTemplates(t *testing.T) {
	target := operations.GenerationTarget{NodeID: "video", Kind: "video", Prompt: "镜头向前移动"}
	metadata := map[string]any{"promptTemplateOperation": prompts.OperationStoryboardVideo, "promptTemplateVariables": map[string]any{"画面": "红伞"}}
	document := map[string]any{"nodes": []any{map[string]any{"id": "video", "metadata": metadata}}}
	fingerprint, err := freezeTeamGenerationPrompt(nil, "team", document, &target)
	if err != nil || fingerprint != "" || target.Prompt != "镜头向前移动" {
		t.Fatalf("video prompt changed: %q %q %v", target.Prompt, fingerprint, err)
	}
	metadata["promptTemplateOperation"] = "unsupported"
	if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unsupported template accepted: %v", err)
	}
	metadata["promptTemplateOperation"] = prompts.OperationStoryboardVideo
	metadata["promptTemplateVariables"] = map[string]any{"画面": 1}
	if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("malformed variables accepted: %v", err)
	}
	metadata["promptTemplateVariables"] = map[string]any{"画面": "红伞"}
	metadata["styleExecutionPlan"] = map[string]any{"style": "unconfirmed"}
	if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); !errors.Is(err, ErrGenerationMode) {
		t.Fatalf("unsupported style enhancement accepted: %v", err)
	}
}

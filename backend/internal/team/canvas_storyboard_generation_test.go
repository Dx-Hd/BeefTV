package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"
)

func TestTeamStoryboardProductionFenceAndRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	var unknown atomic.Bool
	fake := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Method != http.MethodPost || !strings.HasSuffix(r.URL.Path, "/chat/completions") {
			t.Errorf("unexpected model request %s %s", r.Method, r.URL.Path)
		}
		var body struct {
			Model     string `json:"model"`
			MaxTokens int    `json:"max_tokens"`
			Messages  []struct {
				Content string `json:"content"`
			} `json:"messages"`
		}
		if json.NewDecoder(r.Body).Decode(&body) != nil || body.Model != "model" || body.MaxTokens != 100 || len(body.Messages) != 1 || !strings.Contains(body.Messages[0].Content, "合成剧情") {
			t.Errorf("unexpected model input")
		}
		w.Header().Set("Content-Type", "application/json")
		if unknown.Load() {
			_, _ = w.Write([]byte(`{"unexpected":true}`))
			return
		}
		result := `{"title":"测试","rows":[{"durationSeconds":5,"plotDescription":"合成镜头","characters":["阿甲"],"assetBindings":[{"nodeId":"missing","role":"prop","priority":8}]}]}`
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": result}}}})
	}))
	t.Cleanup(fake.Close)
	service, db, group, owner := fixture(t)
	_, invite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invite, "story-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	_, otherInvite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, otherToken, err := service.Join(otherInvite, "story-other", "编辑二", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	_, adminInvite, err := service.Invite(group.ID, owner, RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, adminToken, err := service.Join(adminInvite, "story-admin", "管理员", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	_, viewerInvite, err := service.Invite(group.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, viewerToken, err := service.Join(viewerInvite, "story-viewer", "查看", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": fake.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	otherTeam, err := service.Create(owner.WorkspaceID, "其他合成团队")
	if err != nil {
		t.Fatal(err)
	}
	_, foreignInvite, err := service.Invite(otherTeam.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, foreignToken, err := service.Join(foreignInvite, "story-foreign", "其他团队", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	document := json.RawMessage(`{"id":"story-canvas","revision":0,"title":"合成画布","nodes":[{"id":"script","type":"script","title":"分镜","metadata":{"model":"fixture::model","composerContent":"合成剧情 @[node:source]","storyboardShotCount":"1","storyboardShotDuration":"5","storyboard":{"rows":[{"id":"old","shotNumber":1,"durationSeconds":5}],"visibleColumns":[],"referenceNodeIds":[]}}},{"id":"style","type":"text","title":"画风","metadata":{"workflowKind":"styleboard","stylePresetId":"animation","content":"动画"}},{"id":"source","type":"text","title":"设定","metadata":{"content":"虚构设定"}},{"id":"other","type":"text","title":"保留","metadata":{"content":"不受影响"}}],"connections":[{"id":"context","fromNodeId":"source","toNodeId":"script"},{"id":"old-edge","fromNodeId":"script","toNodeId":"other","fromHandleId":"row:old"},{"id":"other-edge","fromNodeId":"source","toNodeId":"other"}]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	if _, err := generator.QuoteStoryboard(viewerToken, "story-canvas", "script", "fixture::model", 100); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quote: %v", err)
	}
	if _, err := generator.QuoteStoryboard(foreignToken, "story-canvas", "script", "fixture::model", 100); err == nil {
		t.Fatal("another team quoted the storyboard")
	}
	quote, err := generator.QuoteStoryboard(token, "story-canvas", "script", "fixture::model", 100)
	if err != nil || quote.Pricing.Points != 7 || strings.Contains(quote.Confirmation, "fixture-key") {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	request := StoryboardGenerationRequest{OperationID: "story-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, ModelKey: quote.Pricing.ModelKey, CanvasRevision: quote.CanvasRevision, ContextHash: quote.ContextHash, RowsHash: quote.RowsHash, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: quote.Pricing.MaxOutputTokens, ConfirmedPoints: quote.Pricing.Points, Confirmation: quote.Confirmation, Confirmed: true}
	if _, _, err := generator.SubmitStoryboard(token, request); !errors.Is(err, ErrGenerationFunds) {
		t.Fatalf("empty balance: %v", err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "story-fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	unconfirmed := request
	unconfirmed.Confirmed = false
	if _, _, err := generator.SubmitStoryboard(token, unconfirmed); !errors.Is(err, ErrInvalid) {
		t.Fatalf("unconfirmed: %v", err)
	}
	changed := request
	changed.ConfirmedPoints++
	if _, _, err := generator.SubmitStoryboard(token, changed); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("altered quote: %v", err)
	}
	for _, mutate := range []func(*StoryboardGenerationRequest){
		func(item *StoryboardGenerationRequest) { item.ConfigRevision++ },
		func(item *StoryboardGenerationRequest) { item.RateRevision++ },
		func(item *StoryboardGenerationRequest) { item.CanvasRevision++ },
		func(item *StoryboardGenerationRequest) { item.ContextHash = strings.Repeat("b", 64) },
		func(item *StoryboardGenerationRequest) { item.RowsHash = strings.Repeat("b", 64) },
		func(item *StoryboardGenerationRequest) { item.Confirmation = strings.Repeat("b", 64) },
	} {
		stale := request
		mutate(&stale)
		if _, _, err := generator.SubmitStoryboard(token, stale); !errors.Is(err, ErrGenerationChanged) {
			t.Fatalf("stale confirmation: %v", err)
		}
	}
	limit := int64(6)
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, request); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("member limit: %v", err)
	}
	if err := service.SetMemberPointLimit(group.ID, member.ID, owner, nil, 1); err != nil {
		t.Fatal(err)
	}
	type submission struct {
		receipt StoryboardGenerationReceipt
		replay  bool
		err     error
	}
	results := make(chan submission, 2)
	var start sync.WaitGroup
	start.Add(1)
	for range 2 {
		go func() {
			start.Wait()
			receipt, replay, err := generator.SubmitStoryboard(token, request)
			results <- submission{receipt, replay, err}
		}()
	}
	start.Done()
	first, second := <-results, <-results
	if first.err != nil || second.err != nil || first.receipt.TaskID != second.receipt.TaskID || first.replay == second.replay {
		t.Fatalf("same operation: %+v / %+v", first, second)
	}
	receipt := first.receipt
	if receipt.Points != 7 || receipt.NodeID != "script" {
		t.Fatalf("receipt: %+v", receipt)
	}
	if _, err := generator.StoryboardByOperation(otherToken, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member recovery: %v", err)
	}
	if _, err := generator.StoryboardByOperation(foreignToken, request.OperationID); err == nil {
		t.Fatal("another team recovered the operation")
	}
	if _, err := generator.StoryboardByOperation(viewerToken, request.OperationID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer recovery: %v", err)
	}
	if _, _, err := generator.SubmitStoryboard(otherToken, request); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("other member replay: %v", err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", receipt.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if !localtask.TargetBindingFromInput(task.InputJSON).Empty() || len(localtask.CanvasBindTargets(task, nil)) != 0 {
		t.Fatal("storyboard task has a generic canvas output binding")
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	status := waitStoryboardStatus(t, generator, token, request.OperationID)
	if !status.ResultAvailable || status.Receipt.Status != "settled" || calls.Load() != 1 {
		t.Fatalf("result status: %+v calls=%d", status, calls.Load())
	}
	if _, _, err := generator.RecoverTextResult(adminToken, receipt.TaskID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("another administrator recovered storyboard through ordinary text route: %v", err)
	}
	before, err := workspace.Canvas(token, "story-canvas")
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Contains(before, []byte(`"id":"old"`)) || bytes.Contains(before, []byte("合成镜头")) {
		t.Fatalf("generic task unexpectedly wrote the canvas")
	}
	applied, replay, err := generator.ApplyStoryboard(token, request.OperationID, quote.CanvasRevision)
	if err != nil || replay || applied.AppliedRevision <= quote.CanvasRevision {
		t.Fatalf("apply: %+v %t %v", applied, replay, err)
	}
	doc, err := workspace.Canvas(token, "story-canvas")
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Contains(doc, []byte("合成镜头")) || bytes.Contains(doc, []byte(`"id":"old-edge"`)) || !bytes.Contains(doc, []byte(`"id":"other-edge"`)) || !bytes.Contains(doc, []byte("不受影响")) || bytes.Contains(doc, []byte(`"nodeId":"missing"`)) {
		t.Fatalf("applied canvas does not preserve the graph: %s", doc)
	}
	appliedAgain, replay, err := generator.ApplyStoryboard(token, request.OperationID, quote.CanvasRevision)
	if err != nil || !replay || appliedAgain.AppliedRevision != applied.AppliedRevision {
		t.Fatalf("apply replay: %+v %t %v", appliedAgain, replay, err)
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("balance: %+v %v", account, err)
	}
	conflictQuote, err := generator.QuoteStoryboard(token, "story-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	conflictRequest := StoryboardGenerationRequest{OperationID: "conflict-operation", CanvasID: conflictQuote.CanvasID, NodeID: conflictQuote.NodeID, ModelKey: conflictQuote.Pricing.ModelKey, CanvasRevision: conflictQuote.CanvasRevision, ContextHash: conflictQuote.ContextHash, RowsHash: conflictQuote.RowsHash, ConfigRevision: conflictQuote.ConfigRevision, RateRevision: conflictQuote.Pricing.RateRevision, MaxOutputTokens: conflictQuote.Pricing.MaxOutputTokens, ConfirmedPoints: conflictQuote.Pricing.Points, Confirmation: conflictQuote.Confirmation, Confirmed: true}
	if _, _, err := generator.SubmitStoryboard(token, conflictRequest); err != nil {
		t.Fatal(err)
	}
	conflictResult := waitStoryboardStatus(t, generator, token, conflictRequest.OperationID)
	if !conflictResult.ResultAvailable || calls.Load() != 2 {
		t.Fatalf("conflict task result: %+v calls=%d", conflictResult, calls.Load())
	}
	var changedDoc map[string]any
	decoder := json.NewDecoder(bytes.NewReader(doc))
	decoder.UseNumber()
	if err := decoder.Decode(&changedDoc); err != nil {
		t.Fatal(err)
	}
	for _, value := range changedDoc["nodes"].([]any) {
		node := value.(map[string]any)
		if node["id"] == "script" {
			metadata := node["metadata"].(map[string]any)
			rows := metadata["storyboard"].(map[string]any)["rows"].([]any)
			rows[0].(map[string]any)["plotDescription"] = "用户后续修改"
		}
	}
	patch, err := json.Marshal(map[string]any{"nodes": changedDoc["nodes"], "connections": changedDoc["connections"]})
	if err != nil {
		t.Fatal(err)
	}
	saved, _, err := workspace.CommitCanvas(token, "story-canvas", applied.AppliedRevision, patch)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.ApplyStoryboard(token, conflictRequest.OperationID, saved.Revision); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("edited storyboard apply: %v", err)
	}
	preserved, err := workspace.Canvas(token, "story-canvas")
	if err != nil || !bytes.Contains(preserved, []byte("用户后续修改")) {
		t.Fatalf("edited storyboard was lost: %v", err)
	}
	original, err := generator.StoryboardByOperation(token, conflictRequest.OperationID)
	if err != nil || !original.ResultAvailable || !strings.Contains(original.ResultText, "合成镜头") {
		t.Fatalf("original model result not recoverable: %+v %v", original, err)
	}
	unknown.Store(true)
	quote2, err := generator.QuoteStoryboard(token, "story-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	request2 := StoryboardGenerationRequest{OperationID: "unknown-operation", CanvasID: quote2.CanvasID, NodeID: quote2.NodeID, ModelKey: quote2.Pricing.ModelKey, CanvasRevision: quote2.CanvasRevision, ContextHash: quote2.ContextHash, RowsHash: quote2.RowsHash, ConfigRevision: quote2.ConfigRevision, RateRevision: quote2.Pricing.RateRevision, MaxOutputTokens: quote2.Pricing.MaxOutputTokens, ConfirmedPoints: quote2.Pricing.Points, Confirmation: quote2.Confirmation, Confirmed: true}
	secondReceipt, _, err := generator.SubmitStoryboard(token, request2)
	if err != nil {
		t.Fatal(err)
	}
	unknownStatus := waitStoryboardStatus(t, generator, token, request2.OperationID)
	if unknownStatus.RecoveryState != model.TeamTextUnknown || unknownStatus.Receipt.Status != "reserved" || unknownStatus.ResultAvailable || calls.Load() != 3 {
		t.Fatalf("unknown result: %+v calls=%d", unknownStatus, calls.Load())
	}
	if _, _, err := generator.ApplyStoryboard(token, request2.OperationID, quote2.CanvasRevision); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("unknown apply: %v", err)
	}
	replayed, again, err := generator.SubmitStoryboard(token, request2)
	if err != nil || !again || replayed.TaskID != secondReceipt.TaskID || calls.Load() != 3 {
		t.Fatalf("unknown replay: %+v %t %v calls=%d", replayed, again, err, calls.Load())
	}
	request2.OperationID = "new-while-unknown"
	if _, _, err := generator.SubmitStoryboard(token, request2); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("new operation after uncertain send: %v", err)
	}
	account, err = service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 9 {
		t.Fatalf("uncertain send refunded: %+v %v", account, err)
	}
	if member.ID == "" {
		t.Fatal("missing member")
	}
}

func waitStoryboardStatus(t *testing.T, g *Generation, token, operation string) StoryboardGenerationStatus {
	t.Helper()
	deadline := time.NewTimer(15 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(25 * time.Millisecond)
	defer ticker.Stop()
	for {
		status, err := g.StoryboardByOperation(token, operation)
		if err != nil {
			t.Fatal(err)
		}
		if status.TaskStatus == model.TaskStatusSucceeded || status.TaskStatus == model.TaskStatusFailed || status.TaskStatus == model.TaskStatusCancelled {
			return status
		}
		select {
		case <-ticker.C:
		case <-deadline.C:
			t.Fatalf("storyboard worker did not finish: %+v", status)
		}
	}
}

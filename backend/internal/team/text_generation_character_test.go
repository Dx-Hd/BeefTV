package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamTextCharacterFreezesQuoteAndSend(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	const want = "结合 【角色1】 和 【文本1】 续写 【角色1】\n\n【角色1】\n【角色卡：阿甲】\n固定设定\n\n【文本1】\n原稿"
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		calls.Add(1)
		var payload struct {
			Messages []struct{ Content string }
		}
		if err := json.NewDecoder(req.Body).Decode(&payload); err != nil || len(payload.Messages) != 1 || payload.Messages[0].Content != want {
			t.Errorf("dispatched prompt differs from quote: %+v %v", payload, err)
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"合成结果"}}]}`))
	}))
	defer server.Close()
	service, db, group, owner := fixture(t)
	_, invite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invite, "character-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, err := json.Marshal(map[string]any{"channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": server.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err != nil {
		t.Fatal(err)
	}
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	for _, row := range []any{
		&model.Asset{ID: "character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "latest", Title: "阿甲"},
		&model.AssetVersion{ID: "pinned", AssetID: "character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"固定设定"}`},
		&model.AssetVersion{ID: "latest", AssetID: "character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"当前设定"}`},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	document := json.RawMessage(`{"id":"text-canvas","revision":0,"title":"fixture","nodes":[{"id":"person","type":"text","metadata":{"workflowKind":"character","characterAssetId":"character","characterVersionId":"pinned","characterVersionPolicy":"pinned","characterDefinition":{"role":"不可信的画布副本"}}},{"id":"draft","type":"text","metadata":{"content":"原稿"}},{"id":"target","type":"text","metadata":{"model":"fixture::model","prompt":"结合 @角色 1 和 @文本1 续写 @[node:person]"}}],"connections":[{"id":"e1","fromNodeId":"draft","toNodeId":"target"},{"id":"e2","fromNodeId":"person","toNodeId":"target"}]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	quote, err := generator.QuoteText(token, "text-canvas", "target", 100)
	if err != nil || quote.EffectivePrompt != want || len(quote.ReferenceFingerprint) != 64 {
		t.Fatalf("quote: %+v %v", quote, err)
	}
	changeRole := func(role string) {
		t.Helper()
		definition, err := json.Marshal(map[string]string{"role": role})
		if err != nil {
			t.Fatal(err)
		}
		if err := db.Model(&model.AssetVersion{}).Where("id = ?", "pinned").UpdateColumn("definition_json", string(definition)).Error; err != nil {
			t.Fatal(err)
		}
	}
	request := TextGenerationRequest{OperationID: "character-text", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100, ReferenceFingerprint: quote.ReferenceFingerprint}
	changeRole("确认前变更")
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("stale quote accepted: %v", err)
	}
	changeRole("固定设定")
	charge, replayed, err := generator.SubmitText(token, request)
	if err != nil || replayed || charge.Points != 7 || charge.Status != "reserved" {
		t.Fatalf("submit: %+v %t %v", charge, replayed, err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("status", model.TaskStatusRunning).Error; err != nil {
		t.Fatal(err)
	}
	attempt := func() error {
		t.Helper()
		ctx := generation.WithRuntime(context.Background(), generation.Runtime{Call: generation.CallMeta{UserID: group.ID, TaskID: charge.TaskID, ProjectID: charge.CanvasID, TaskType: "canvas_text", RequestKind: "create"}, StoryboardSkills: generator})
		wire, _ := json.Marshal(map[string]any{"model": "model", "messages": []map[string]any{{"role": "user", "content": want}}, "max_tokens": 100})
		upstream, err := http.NewRequestWithContext(ctx, http.MethodPost, generation.APIURL(server.URL, generation.ChatCompletionsPath), bytes.NewReader(wire))
		if err != nil {
			t.Fatal(err)
		}
		upstream.Header.Set("Authorization", "Bearer fixture-key")
		upstream.Header.Set("Content-Type", "application/json")
		handled, _, _, err := generation.InterceptTeamText(upstream, repository.New(db), nil)
		if !handled {
			t.Fatal("paid text send bypassed its fence")
		}
		return err
	}
	changeRole("发送前变更")
	if err := attempt(); !errors.Is(err, generation.ErrTeamTextFence) || calls.Load() != 0 {
		t.Fatalf("changed character reached upstream: %v calls=%d", err, calls.Load())
	}
	changeRole("固定设定")
	if err := attempt(); err != nil || calls.Load() != 1 {
		t.Fatalf("confirmed prompt not sent: %v calls=%d", err, calls.Load())
	}
	if err := attempt(); !errors.Is(err, generation.ErrTeamTextFence) || calls.Load() != 1 {
		t.Fatalf("second transport was admitted: %v calls=%d", err, calls.Load())
	}
	// Simulate losing the worker after the wire receipt was persisted.
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	result, text, err := generator.RecoverTextResult(token, charge.TaskID)
	if err != nil || result.Status != "settled" || !strings.Contains(text, "合成结果") {
		t.Fatalf("original result not recovered: %+v %q %v", result, text, err)
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("expected one charge: %d %v", account.Account.Balance, err)
	}
}

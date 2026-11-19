package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamTextPlainPromptRejectsRevokedMemberBeforeSend(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		calls.Add(1)
		var payload struct {
			Messages []struct{ Content string }
		}
		if err := json.NewDecoder(req.Body).Decode(&payload); err != nil || len(payload.Messages) != 1 || payload.Messages[0].Content != "普通文本" {
			t.Errorf("unexpected wire prompt: %+v %v", payload, err)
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
	member, token, err := service.Join(invite, "plain-text-editor", "fixture", "fixture-password")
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
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"plain-canvas","revision":0,"title":"fixture","nodes":[{"id":"target","type":"text","metadata":{"model":"fixture::model","prompt":"普通文本"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	quote, err := generator.QuoteText(token, "plain-canvas", "target", 100)
	if err != nil || quote.ReferenceFingerprint != "" {
		t.Fatalf("plain quote: %+v %v", quote, err)
	}
	charge, replay, err := generator.SubmitText(token, TextGenerationRequest{OperationID: "plain-text", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100})
	if err != nil || replay || charge.Status != "reserved" {
		t.Fatalf("submit: %+v replay=%t err=%v", charge, replay, err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("status", model.TaskStatusRunning).Error; err != nil {
		t.Fatal(err)
	}
	attempt := func(withValidator bool) error {
		t.Helper()
		runtime := generation.Runtime{Call: generation.CallMeta{UserID: group.ID, TaskID: charge.TaskID, ProjectID: charge.CanvasID, TaskType: "canvas_text", RequestKind: "create"}}
		if withValidator {
			runtime.StoryboardSkills = generator
		}
		ctx := generation.WithRuntime(context.Background(), runtime)
		wire, err := json.Marshal(map[string]any{"model": "model", "messages": []map[string]any{{"role": "user", "content": "普通文本"}}, "max_tokens": 100})
		if err != nil {
			t.Fatal(err)
		}
		upstream, err := http.NewRequestWithContext(ctx, http.MethodPost, generation.APIURL(server.URL, generation.ChatCompletionsPath), bytes.NewReader(wire))
		if err != nil {
			t.Fatal(err)
		}
		upstream.Header.Set("Authorization", "Bearer fixture-key")
		upstream.Header.Set("Content-Type", "application/json")
		handled, _, _, err := generation.InterceptTeamText(upstream, repository.New(db), nil)
		if !handled {
			t.Fatal("team text bypassed its paid-send fence")
		}
		return err
	}
	deny := func(name string, withValidator bool) {
		t.Helper()
		if err := attempt(withValidator); !errors.Is(err, generation.ErrTeamTextFence) || calls.Load() != 0 {
			t.Fatalf("%s reached upstream: %v calls=%d", name, err, calls.Load())
		}
		var saved model.TeamTextSubmission
		if err := db.Where("task_id = ?", charge.TaskID).First(&saved).Error; err != nil || saved.State != model.TeamTextReady {
			t.Fatalf("%s changed send state: %+v %v", name, saved, err)
		}
	}
	if err := service.UpdateMember(group.ID, member.ID, owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	deny("member role revoked", true)
	if err := service.UpdateMember(group.ID, member.ID, owner, RoleEditor, nil); err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).UpdateColumn("active", false).Error; err != nil {
		t.Fatal(err)
	}
	deny("member deactivated", true)
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).UpdateColumn("active", true).Error; err != nil {
		t.Fatal(err)
	}
	deny("missing validator", false)
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil || task.ClientOperationID == nil {
		t.Fatalf("task operation key missing: %v", err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("client_operation_id", nil).Error; err != nil {
		t.Fatal(err)
	}
	deny("missing operation key", true)
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("client_operation_id", *task.ClientOperationID).Error; err != nil {
		t.Fatal(err)
	}
	if err := attempt(true); err != nil || calls.Load() != 1 {
		t.Fatalf("valid send: %v calls=%d", err, calls.Load())
	}
	if err := db.Model(&model.Task{}).Where("id = ?", charge.TaskID).UpdateColumn("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	result, text, err := generator.RecoverTextResult(token, charge.TaskID)
	if err != nil || result.Status != "settled" || text != "合成结果" || calls.Load() != 1 {
		t.Fatalf("recover accepted result: %+v %q %v calls=%d", result, text, err, calls.Load())
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("expected one reservation: balance=%d err=%v", account.Account.Balance, err)
	}
}

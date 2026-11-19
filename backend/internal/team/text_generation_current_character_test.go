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

func TestTeamTextCurrentCharacterQuoteAndSendFence(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	const want = "续写 【角色1】\n\n【角色1】\n【角色卡：阿甲】\n当前设定"
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		calls.Add(1)
		var payload struct {
			Messages []struct{ Content string }
		}
		if err := json.NewDecoder(req.Body).Decode(&payload); err != nil || len(payload.Messages) != 1 || payload.Messages[0].Content != want {
			t.Errorf("sent prompt differs from quote: %+v %v", payload, err)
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
	member, token, err := service.Join(invite, "current-character-editor", "fixture", "fixture-password")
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
		&model.AssetVersion{ID: "previous", AssetID: "character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"原设定"}`},
		&model.AssetVersion{ID: "latest", AssetID: "character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"当前设定"}`},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	document := json.RawMessage(`{"id":"text-canvas","revision":0,"title":"fixture","nodes":[{"id":"person","type":"text","metadata":{"workflowKind":"character","characterAssetId":"character","characterVersionId":"previous","characterVersionPolicy":"current"}},{"id":"target","type":"text","metadata":{"model":"fixture::model","prompt":"续写 @[node:person]"}}],"connections":[{"id":"edge","fromNodeId":"person","toNodeId":"target"}]}`)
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
		t.Fatalf("current quote: %+v %v", quote, err)
	}
	request := TextGenerationRequest{OperationID: "current-character", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100, ReferenceFingerprint: quote.ReferenceFingerprint}
	update := func(value any, id, column string, replacement any) {
		t.Helper()
		if err := db.Model(value).Where("id = ?", id).UpdateColumn(column, replacement).Error; err != nil {
			t.Fatal(err)
		}
	}
	update(&model.Asset{}, "character", "primary_version_id", "previous")
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed current version accepted at admission: %v", err)
	}
	changed, err := generator.QuoteText(token, "text-canvas", "target", 100)
	if err != nil || changed.ReferenceFingerprint == quote.ReferenceFingerprint || !strings.Contains(changed.EffectivePrompt, "原设定") {
		t.Fatalf("changed current quote: %+v %v", changed, err)
	}
	update(&model.Asset{}, "character", "primary_version_id", "latest")
	charge, replay, err := generator.SubmitText(token, request)
	if err != nil || replay || charge.Status != "reserved" || charge.Points != 7 {
		t.Fatalf("submit: %+v replay=%t err=%v", charge, replay, err)
	}
	update(&model.Task{}, charge.TaskID, "status", model.TaskStatusRunning)
	attempt := func(withValidator bool) error {
		t.Helper()
		runtime := generation.Runtime{Call: generation.CallMeta{UserID: group.ID, TaskID: charge.TaskID, ProjectID: charge.CanvasID, TaskType: "canvas_text", RequestKind: "create"}}
		if withValidator {
			runtime.StoryboardSkills = generator
		}
		ctx := generation.WithRuntime(context.Background(), runtime)
		wire, err := json.Marshal(map[string]any{"model": "model", "messages": []map[string]any{{"role": "user", "content": want}}, "max_tokens": 100})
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
	deny("missing reference validator", false)
	update(&model.Asset{}, "character", "primary_version_id", "previous")
	deny("changed current version", true)
	update(&model.Asset{}, "character", "primary_version_id", "latest")
	update(&model.AssetVersion{}, "latest", "status", model.AssetVersionStatusArchived)
	deny("archived version", true)
	update(&model.AssetVersion{}, "latest", "status", model.AssetVersionStatusConfirmed)
	update(&model.Asset{}, "character", "status", model.AssetVersionStatusArchived)
	deny("archived character", true)
	update(&model.Asset{}, "character", "status", model.AssetVersionStatusConfirmed)
	update(&model.TeamMember{}, member.ID, "role", RoleViewer)
	deny("member role revoked", true)
	update(&model.TeamMember{}, member.ID, "role", RoleEditor)
	update(&model.TeamMember{}, member.ID, "active", false)
	deny("member deactivated", true)
	update(&model.TeamMember{}, member.ID, "active", true)
	update(&model.TeamGenerationCharge{}, charge.ID, "status", "settled")
	deny("already settled charge", true)
	update(&model.TeamGenerationCharge{}, charge.ID, "status", "reserved")
	if err := attempt(true); err != nil || calls.Load() != 1 {
		t.Fatalf("confirmed current version not sent: %v calls=%d", err, calls.Load())
	}
	update(&model.Asset{}, "character", "primary_version_id", "previous")
	update(&model.Task{}, charge.TaskID, "status", model.TaskStatusFailed)
	result, text, err := generator.RecoverTextResult(token, charge.TaskID)
	if err != nil || result.Status != "settled" || text != "合成结果" || calls.Load() != 1 {
		t.Fatalf("recover accepted result after source changed: %+v %q %v calls=%d", result, text, err, calls.Load())
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 23 {
		t.Fatalf("expected one reservation: balance=%d err=%v", account.Account.Balance, err)
	}
}

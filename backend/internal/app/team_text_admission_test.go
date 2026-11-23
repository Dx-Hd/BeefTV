package app

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/protocol"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

func TestTeamTextProductionPortsAndWorkerWithSyntheticConfig(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	wires := make(chan map[string]any, 4)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var body map[string]any
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil {
			t.Errorf("fake model request: %v", err)
		}
		select {
		case wires <- body:
		default:
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"合成结果"}}]}`))
	}))
	defer server.Close()
	dsn := filepath.Join(t.TempDir(), "synthetic.sqlite") + "?_busy_timeout=5000&_journal_mode=WAL&_foreign_keys=on&_synchronous=NORMAL"
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: dsn})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = sqlDB.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.AutoMigrate(&model.TeamTextSubmission{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	local := NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": server.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "fixture")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	_, invite, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invite, "editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"canvas","revision":0,"title":"fixture","nodes":[{"id":"node","type":"text","title":"text","metadata":{"model":"fixture::model","prompt":"hello"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 3, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 10, ""); err != nil {
		t.Fatal(err)
	}
	generator := team.NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	models, err := generator.TextModels(token)
	if err != nil || len(models) != 1 || models[0].ModelKey != "fixture::model" {
		t.Fatalf("models = %+v %v", models, err)
	}
	quote, err := generator.QuoteText(token, "canvas", "node", 100)
	if err != nil {
		t.Fatal(err)
	}
	request := team.TextGenerationRequest{OperationID: "op", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100}
	charge, replayed, err := generator.SubmitText(token, request)
	if err != nil || replayed {
		t.Fatalf("admit = %+v %t %v", charge, replayed, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	plain, err := local.decryptTaskInputJSON(task.InputJSON)
	if err != nil {
		t.Fatal(err)
	}
	var input generation.Input
	if err := json.Unmarshal([]byte(plain), &input); err != nil {
		t.Fatal(err)
	}
	input.Config, err = local.resolveProviderConfig(input.Config)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Update("status", model.TaskStatusRunning).Error; err != nil {
		t.Fatal(err)
	}
	ctx := generation.WithRuntime(context.Background(), generation.Runtime{Call: generation.CallMeta{UserID: group.ID, TaskID: task.ID, ProjectID: "canvas", TaskType: "canvas_text", RequestKind: "create"}, StoryboardSkills: generator})
	if handled, err := generation.PrepareTeamTextInput(ctx, repository.New(db), &input); !handled || err != nil {
		t.Fatalf("preflight = %t %v", handled, err)
	}
	adapter, found := protocol.Builtins().Resolve("chat-completion")
	if !found {
		t.Fatal("fixture protocol missing")
	}
	spec, err := adapter.BuildCreate(ctx, protocol.RequestContext{BaseURL: input.Config.BaseURL, Request: generation.ProtocolRequestFor(input, adapter)})
	if err != nil {
		t.Fatal(err)
	}
	guard := generation.NewTeamPricingGuard(repository.New(db))
	if handled, err := guard.CheckTeamTextSpec(ctx, input.Config, &spec); !handled || err != nil {
		t.Fatalf("text protocol spec = %t %v", handled, err)
	}
	badSpec := spec
	badBody := map[string]any{}
	for key, value := range spec.Body.(map[string]any) {
		badBody[key] = value
	}
	badBody["max_tokens"] = 101
	badSpec.Body = badBody
	badPath := spec
	badPath.Path = "/other"
	badHeaders := spec
	badHeaders.Headers = map[string]string{"X-Fixture": "altered"}
	for name, candidate := range map[string]protocol.RequestSpec{"output limit": badSpec, "path": badPath, "headers": badHeaders} {
		if handled, err := guard.CheckTeamTextSpec(ctx, input.Config, &candidate); !handled || err == nil {
			t.Fatalf("altered protocol %s was accepted", name)
		}
	}
	badConfig := input.Config
	badConfig.BaseURL = server.URL + "/other"
	if handled, err := guard.CheckTeamTextSpec(ctx, badConfig, &spec); !handled || err == nil || calls.Load() != 0 {
		t.Fatalf("altered protocol target was accepted: handled=%t err=%v calls=%d", handled, err, calls.Load())
	}
	body, contentType, err := generation.ProtocolRequestBody(ctx, input.Config, spec)
	if err != nil {
		t.Fatal(err)
	}
	target, err := generation.ProtocolRequestURL(input.Config.BaseURL, spec)
	if err != nil {
		t.Fatal(err)
	}
	upstream, err := http.NewRequestWithContext(ctx, spec.Method, target, body)
	if err != nil {
		t.Fatal(err)
	}
	upstream.Header.Set("Content-Type", contentType)
	outbound.ApplyOutboundHeaders(upstream, input.Config.Headers)
	if err := generation.ApplyProtocolAuth(upstream, input.Config, spec.Auth); err != nil {
		t.Fatal(err)
	}
	if handled, _, _, err := generation.InterceptTeamText(upstream, repository.New(db), nil); !handled || err != nil || calls.Load() != 1 {
		t.Fatalf("fenced request = %t %v calls=%d", handled, err, calls.Load())
	}
	var submission model.TeamTextSubmission
	if err := db.First(&submission, "task_id = ?", task.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Updates(map[string]any{"status": model.TaskStatusSucceeded, "result_json": submission.ResultJSON}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", group.ID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
			return err
		}
		_, err := team.ReconcileTeamText(tx, charge)
		return err
	}); err != nil {
		t.Fatal(err)
	}
	if err := db.First(&task, "id = ?", task.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := local.recoverCanvasTaskBindings(task); err != nil {
		t.Fatal(err)
	}
	raw, err := local.CanvasService().UserCanvasProject(group.ID, "canvas")
	if err != nil {
		t.Fatal(err)
	}
	var document struct {
		Nodes []struct {
			Metadata map[string]any `json:"metadata"`
		} `json:"nodes"`
	}
	if json.Unmarshal(raw, &document) != nil || len(document.Nodes) != 1 || document.Nodes[0].Metadata["content"] != "合成结果" {
		t.Fatalf("canvas binding = %s", raw)
	}

	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"worker-canvas","revision":0,"title":"fixture","nodes":[{"id":"worker-node","type":"text","title":"text","metadata":{"model":"fixture::model","prompt":"worker hello"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	workerQuote, err := generator.QuoteText(token, "worker-canvas", "worker-node", 100)
	if err != nil {
		t.Fatal(err)
	}
	workerCharge, _, err := generator.SubmitText(token, team.TextGenerationRequest{OperationID: "worker-op", CanvasID: workerQuote.CanvasID, NodeID: workerQuote.NodeID, CanvasRevision: workerQuote.CanvasRevision, ConfigRevision: workerQuote.ConfigRevision, RateRevision: workerQuote.Pricing.RateRevision, MaxOutputTokens: 100})
	if err != nil {
		t.Fatal(err)
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		if err := local.StopWorker(ctx); err != nil {
			t.Errorf("stop synthetic worker: %v", err)
		}
	})
	deadline := time.NewTimer(15 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(25 * time.Millisecond)
	defer ticker.Stop()
	var workerTask model.Task
	for {
		if err := db.First(&workerTask, "id = ?", workerCharge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if workerTask.Status == model.TaskStatusSucceeded || workerTask.Status == model.TaskStatusFailed || workerTask.Status == model.TaskStatusCancelled {
			break
		}
		select {
		case <-ticker.C:
		case <-deadline.C:
			t.Fatalf("synthetic worker did not finish: status=%s stage=%s", workerTask.Status, workerTask.Stage)
		}
	}
	if workerTask.Status != model.TaskStatusSucceeded {
		t.Fatalf("synthetic worker failed: status=%s stage=%s error=%s calls=%d", workerTask.Status, workerTask.Stage, workerTask.Error, calls.Load())
	}
	var workerSubmission model.TeamTextSubmission
	if err := db.First(&workerSubmission, "task_id = ?", workerCharge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if workerSubmission.State != model.TeamTextReceived || calls.Load() != 2 {
		t.Fatalf("worker fence: state=%s calls=%d", workerSubmission.State, calls.Load())
	}
	<-wires
	workerWire := <-wires
	messages, err := json.Marshal(workerWire["messages"])
	if err != nil || workerWire["model"] != "model" || workerWire["max_tokens"] != float64(100) || string(messages) != `[{"content":"worker hello","role":"user"}]` {
		t.Fatalf("worker wire parameters = %v", workerWire)
	}
	status, err := generator.TextStatus(token, workerTask.ID)
	if err != nil || status.Charge.Status != "settled" {
		t.Fatalf("worker settlement = %+v %v", status, err)
	}
	if err := local.recoverCanvasTaskBindings(workerTask); err != nil {
		t.Fatal(err)
	}
	workerCanvas, err := local.CanvasService().UserCanvasProject(group.ID, "worker-canvas")
	if err != nil {
		t.Fatal(err)
	}
	var workerDocument struct {
		Nodes []struct {
			Metadata map[string]any `json:"metadata"`
		} `json:"nodes"`
	}
	if json.Unmarshal(workerCanvas, &workerDocument) != nil || len(workerDocument.Nodes) != 1 || workerDocument.Nodes[0].Metadata["content"] != "合成结果" {
		t.Fatalf("worker canvas binding = %s", workerCanvas)
	}
}

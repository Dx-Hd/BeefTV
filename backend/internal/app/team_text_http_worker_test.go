package app_test

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/handler"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamTextHTTPAndProductionWorker(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	gin.SetMode(gin.TestMode)
	var calls atomic.Int32
	wires := make(chan map[string]any, 1)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var payload map[string]any
		if err := json.NewDecoder(r.Body).Decode(&payload); err != nil {
			t.Errorf("fake model request: %v", err)
		}
		select {
		case wires <- payload:
		default:
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = io.WriteString(w, `{"choices":[{"message":{"content":"合成结果"}}]}`)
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
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, err := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": server.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err != nil {
		t.Fatal(err)
	}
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
	_, viewerInvite, err := teams.Invite(group.ID, owner, team.RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, viewerToken, err := teams.Join(viewerInvite, "viewer", "viewer", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	for _, canvasID := range []string{"canvas", "cancel-canvas"} {
		nodes := []any{map[string]any{"id": "node", "type": "text", "metadata": map[string]any{"model": "fixture::model", "prompt": "worker hello"}}}
		if canvasID == "canvas" {
			nodes = append(nodes, map[string]any{"id": "unrelated", "type": "text", "metadata": map[string]any{"content": "保留", "large": json.Number("9007199254740993"), "nested": []any{json.Number("18446744073709551615"), map[string]any{"negative": json.Number("-9223372036854775807")}}}})
		}
		document, err := json.Marshal(map[string]any{"id": canvasID, "revision": 0, "title": "fixture", "nodes": nodes, "connections": []any{}})
		if err != nil {
			t.Fatal(err)
		}
		if _, err := workspace.CreateCanvas(token, document); err != nil {
			t.Fatal(err)
		}
	}
	rates := points.New(db)
	if _, err := rates.SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 3, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 10, ""); err != nil {
		t.Fatal(err)
	}
	mediaGeneration := team.NewGeneration(db, local, local.TaskService())
	textGeneration := mediaGeneration.WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(textGeneration)
	router := handler.TeamMemberHandler(teams, rates, workspace, mediaGeneration, textGeneration, "owner")
	request := func(method, path, bearer string, input any, output any) *httptest.ResponseRecorder {
		t.Helper()
		var body io.Reader
		if input != nil {
			encoded, err := json.Marshal(input)
			if err != nil {
				t.Fatal(err)
			}
			body = bytes.NewReader(encoded)
		}
		req := httptest.NewRequest(method, path, body)
		if bearer != "" {
			req.Header.Set("Authorization", "Bearer "+bearer)
		}
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, req)
		if output != nil {
			var envelope struct {
				Code int             `json:"code"`
				Data json.RawMessage `json:"data"`
				Msg  string          `json:"msg"`
			}
			if err := json.Unmarshal(recorder.Body.Bytes(), &envelope); err != nil || recorder.Code != http.StatusOK || envelope.Code != app.CodeOK {
				t.Fatalf("%s %s: status=%d response=%s err=%v", method, path, recorder.Code, recorder.Body.String(), err)
			}
			if err := json.Unmarshal(envelope.Data, output); err != nil {
				t.Fatalf("%s %s data: %v", method, path, err)
			}
		}
		return recorder
	}
	if denied := request(http.MethodGet, "/api/team/text-models", "", nil, nil); denied.Code != http.StatusUnauthorized {
		t.Fatalf("unauthenticated model list status=%d", denied.Code)
	}
	var models struct {
		Models []team.TextModelView `json:"models"`
	}
	modelResponse := request(http.MethodGet, "/api/team/text-models", token, nil, &models)
	if len(models.Models) != 1 || models.Models[0].ModelKey != "fixture::model" || models.Models[0].PointsPerCall != 3 || strings.Contains(modelResponse.Body.String(), "fixture-key") || strings.Contains(modelResponse.Body.String(), server.URL) {
		t.Fatalf("text model response = %s", modelResponse.Body.String())
	}
	submit := func(canvasID, operationID string) (team.TextGenerationRequest, model.TeamGenerationCharge) {
		t.Helper()
		var quote team.TextGenerationQuote
		request(http.MethodPost, "/api/team/text-generation/quote", token, map[string]any{"canvasId": canvasID, "nodeId": "node", "maxOutputTokens": 100}, &quote)
		if quote.Pricing.Points != 3 || quote.Pricing.MaxOutputTokens != 100 {
			t.Fatalf("quote = %+v", quote)
		}
		input := team.TextGenerationRequest{OperationID: operationID, CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100}
		var result struct {
			Charge   model.TeamGenerationCharge `json:"charge"`
			Replayed bool                       `json:"replayed"`
		}
		request(http.MethodPost, "/api/team/text-generation/submit", token, input, &result)
		if result.Replayed || result.Charge.Kind != "text" || result.Charge.Status != "reserved" {
			t.Fatalf("submit = %+v", result)
		}
		return input, result.Charge
	}
	readUnrelated := func() map[string]any {
		t.Helper()
		raw, err := local.CanvasService().UserCanvasProject(group.ID, "canvas")
		if err != nil {
			t.Fatal(err)
		}
		var document struct {
			Nodes []map[string]any `json:"nodes"`
		}
		decoder := json.NewDecoder(bytes.NewReader(raw))
		decoder.UseNumber()
		if err := decoder.Decode(&document); err != nil {
			t.Fatal(err)
		}
		for _, node := range document.Nodes {
			if node["id"] == "unrelated" {
				metadata, ok := node["metadata"].(map[string]any)
				if !ok {
					t.Fatal("unrelated node metadata is missing")
				}
				return metadata
			}
		}
		t.Fatal("unrelated node is missing")
		return nil
	}
	before := readUnrelated()
	if before["large"] != json.Number("9007199254740993") {
		t.Fatalf("large integer not preserved by fixture: %v", before["large"])
	}
	input, charge := submit("canvas", "operation")
	if after := readUnrelated(); !reflect.DeepEqual(before, after) {
		t.Fatalf("unrelated node changed during admission: before=%v after=%v", before, after)
	}
	var viewerStatus team.GenerationStatus
	request(http.MethodGet, "/api/team/text-generation/task/"+charge.TaskID, viewerToken, nil, &viewerStatus)
	if viewerStatus.Charge.ID != charge.ID {
		t.Fatalf("viewer status = %+v", viewerStatus)
	}
	for _, action := range []string{"cancel", "recover"} {
		denied := request(http.MethodPost, "/api/team/text-generation/task/"+charge.TaskID+"/"+action, viewerToken, nil, nil)
		if denied.Code != http.StatusForbidden {
			t.Fatalf("viewer %s status=%d", action, denied.Code)
		}
	}
	var replay struct {
		Charge   model.TeamGenerationCharge `json:"charge"`
		Replayed bool                       `json:"replayed"`
	}
	request(http.MethodPost, "/api/team/text-generation/submit", token, input, &replay)
	if !replay.Replayed || replay.Charge.ID != charge.ID || replay.Charge.TaskID != charge.TaskID {
		t.Fatalf("replay = %+v", replay)
	}
	var receipt struct {
		Charge model.TeamGenerationCharge `json:"charge"`
	}
	request(http.MethodGet, "/api/team/text-generation/by-operation/operation", token, nil, &receipt)
	if receipt.Charge.ID != charge.ID || receipt.Charge.TaskID != charge.TaskID {
		t.Fatalf("operation receipt = %+v", receipt)
	}
	_, cancelCharge := submit("cancel-canvas", "cancel-operation")
	var cancelled team.GenerationStatus
	request(http.MethodPost, "/api/team/text-generation/task/"+cancelCharge.TaskID+"/cancel", token, nil, &cancelled)
	if cancelled.Task != model.TaskStatusCancelled || cancelled.Charge.Status != "refunded" || calls.Load() != 0 {
		t.Fatalf("cancel before worker = %+v calls=%d", cancelled, calls.Load())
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
	var task model.Task
	for {
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status == model.TaskStatusSucceeded || task.Status == model.TaskStatusFailed || task.Status == model.TaskStatusCancelled {
			break
		}
		select {
		case <-ticker.C:
		case <-deadline.C:
			t.Fatalf("worker did not finish: status=%s stage=%s", task.Status, task.Stage)
		}
	}
	if task.Status != model.TaskStatusSucceeded {
		t.Fatalf("worker failed: status=%s stage=%s error=%s calls=%d", task.Status, task.Stage, task.Error, calls.Load())
	}
	var saved model.TeamTextSubmission
	if err := db.First(&saved, "task_id = ?", task.ID).Error; err != nil {
		t.Fatal(err)
	}
	if saved.State != model.TeamTextReceived || calls.Load() != 1 {
		t.Fatalf("worker fence: state=%s calls=%d", saved.State, calls.Load())
	}
	wire := <-wires
	messages, err := json.Marshal(wire["messages"])
	if err != nil || wire["model"] != "model" || wire["max_tokens"] != float64(100) || string(messages) != `[{"content":"worker hello","role":"user"}]` {
		t.Fatalf("worker wire = %v", wire)
	}
	var status team.GenerationStatus
	request(http.MethodGet, "/api/team/text-generation/task/"+task.ID, token, nil, &status)
	if status.Charge.Status != "settled" || status.Task != model.TaskStatusSucceeded {
		t.Fatalf("status = %+v", status)
	}
	var recovered struct {
		Charge model.TeamGenerationCharge `json:"charge"`
		Text   string                     `json:"text"`
	}
	request(http.MethodPost, "/api/team/text-generation/task/"+task.ID+"/recover", token, nil, &recovered)
	if recovered.Charge.ID != charge.ID || recovered.Text != "合成结果" || calls.Load() != 1 {
		t.Fatalf("recover = %+v calls=%d", recovered, calls.Load())
	}
	if err := local.RecoverIncompleteGenerationDeliveries(0); err != nil {
		t.Fatal(err)
	}
	raw, err := local.CanvasService().UserCanvasProject(group.ID, "canvas")
	if err != nil {
		t.Fatal(err)
	}
	var canvas struct {
		Nodes []struct {
			ID       string         `json:"id"`
			Metadata map[string]any `json:"metadata"`
		} `json:"nodes"`
	}
	if json.Unmarshal(raw, &canvas) != nil {
		t.Fatalf("canvas binding = %s", raw)
	}
	matched := false
	for _, node := range canvas.Nodes {
		if node.ID == "node" && node.Metadata["content"] == "合成结果" {
			matched = true
		}
	}
	if !matched {
		t.Fatalf("canvas binding = %s", raw)
	}
}

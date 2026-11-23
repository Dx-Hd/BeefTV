package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamCanvasStoryboardMemberRoutes(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	gin.SetMode(gin.TestMode)
	var calls atomic.Int32
	fake := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": `{"title":"测试","rows":[{"durationSeconds":5,"plotDescription":"合成镜头"}]}`}}}})
	}))
	t.Cleanup(fake.Close)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "storyboard.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("owner", "测试团队")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := members.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(group.ID, "editor", team.RoleEditor)
	admin := join(group.ID, "admin", team.RoleAdmin)
	viewer := join(group.ID, "viewer", team.RoleViewer)
	outsider := join(foreign.ID, "outsider", team.RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": fake.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"canvas","revision":0,"title":"测试","nodes":[{"id":"script","type":"script","metadata":{"model":"fixture::model","prompt":"合成剧情","storyboardShotCount":"1","storyboardShotDuration":"5","storyboard":{"rows":[]}}},{"id":"style","type":"text","title":"画风","metadata":{"workflowKind":"styleboard","stylePresetId":"animation","content":"动画"}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	rates := points.New(db)
	if _, err := rates.SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	media := team.NewGeneration(db, local, local.TaskService())
	generator := media.WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	router := TeamMemberHandler(members, rates, workspace, media, generator, "owner")
	call := func(method, path, token string, input any) *httptest.ResponseRecorder {
		t.Helper()
		var body []byte
		if input != nil {
			body, err = json.Marshal(input)
			if err != nil {
				t.Fatal(err)
			}
		}
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, req)
		return recorder
	}
	decode := func(recorder *httptest.ResponseRecorder, target any) {
		t.Helper()
		if recorder.Code != http.StatusOK {
			t.Fatalf("status=%d response=%s", recorder.Code, recorder.Body.String())
		}
		var body struct {
			Code int             `json:"code"`
			Data json.RawMessage `json:"data"`
		}
		if json.Unmarshal(recorder.Body.Bytes(), &body) != nil || body.Code != 0 || json.Unmarshal(body.Data, target) != nil {
			t.Fatalf("bad response %s", recorder.Body.String())
		}
	}
	path := "/api/team/storyboard-generation"
	quoteInput := map[string]any{"canvasId": "canvas", "nodeId": "script", "modelKey": "fixture::model", "maxOutputTokens": 100}
	if got := call(http.MethodPost, path+"/quote", "", quoteInput); got.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous: %d", got.Code)
	}
	if got := call(http.MethodPost, path+"/quote", viewer, quoteInput); got.Code != http.StatusForbidden {
		t.Fatalf("viewer: %d", got.Code)
	}
	if got := call(http.MethodPost, path+"/quote", outsider, quoteInput); got.Code != http.StatusNotFound {
		t.Fatalf("other team: %d %s", got.Code, got.Body.String())
	}
	bad := map[string]any{"canvasId": "canvas", "nodeId": "script", "modelKey": "fixture::model", "maxOutputTokens": 100, "prompt": "client supplied"}
	if got := call(http.MethodPost, path+"/quote", editor, bad); got.Code != http.StatusBadRequest {
		t.Fatalf("extra field: %d", got.Code)
	}
	response := call(http.MethodPost, path+"/quote", editor, quoteInput)
	if strings.Contains(response.Body.String(), "fixture-key") || strings.Contains(response.Body.String(), fake.URL) {
		t.Fatal("quote exposed model configuration")
	}
	var quote team.StoryboardGenerationQuote
	decode(response, &quote)
	request := team.StoryboardGenerationRequest{OperationID: "operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, ModelKey: quote.Pricing.ModelKey, CanvasRevision: quote.CanvasRevision, ContextHash: quote.ContextHash, RowsHash: quote.RowsHash, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: quote.Pricing.MaxOutputTokens, ConfirmedPoints: quote.Pricing.Points, Confirmation: quote.Confirmation, Confirmed: true}
	var result struct {
		Receipt  team.StoryboardGenerationReceipt `json:"receipt"`
		Replayed bool                             `json:"replayed"`
	}
	decode(call(http.MethodPost, path+"/submit", editor, request), &result)
	if result.Replayed || result.Receipt.Points != 7 {
		t.Fatalf("submit: %+v", result)
	}
	var replay struct {
		Receipt  team.StoryboardGenerationReceipt `json:"receipt"`
		Replayed bool                             `json:"replayed"`
	}
	decode(call(http.MethodPost, path+"/submit", editor, request), &replay)
	if !replay.Replayed || replay.Receipt.TaskID != result.Receipt.TaskID {
		t.Fatalf("replay: %+v", replay)
	}
	if got := call(http.MethodGet, path+"/by-operation/operation", admin, nil); got.Code != http.StatusForbidden {
		t.Fatalf("admin original operation: %d", got.Code)
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	deadline := time.NewTimer(15 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(25 * time.Millisecond)
	defer ticker.Stop()
	var status team.StoryboardGenerationStatus
	for {
		decode(call(http.MethodGet, path+"/by-operation/operation", editor, nil), &status)
		if status.ResultAvailable {
			break
		}
		select {
		case <-ticker.C:
		case <-deadline.C:
			t.Fatalf("worker pending: %+v", status)
		}
	}
	if got := call(http.MethodPost, "/api/team/text-generation/task/"+result.Receipt.TaskID+"/recover", admin, nil); got.Code != http.StatusForbidden {
		t.Fatalf("admin ordinary text recovery: %d %s", got.Code, got.Body.String())
	}
	var applied struct {
		Receipt  team.StoryboardGenerationReceipt `json:"receipt"`
		Replayed bool                             `json:"replayed"`
	}
	decode(call(http.MethodPost, path+"/by-operation/operation/apply", editor, map[string]any{"canvasRevision": quote.CanvasRevision}), &applied)
	if applied.Replayed || applied.Receipt.AppliedRevision <= quote.CanvasRevision || calls.Load() != 1 {
		t.Fatalf("apply: %+v calls=%d", applied, calls.Load())
	}
}

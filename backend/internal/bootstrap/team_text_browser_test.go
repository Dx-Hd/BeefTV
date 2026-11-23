package bootstrap

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

func TestTeamTextProductionBrowser(t *testing.T) {
	webDir := strings.TrimSpace(os.Getenv("TEAM_TEXT_WEB_BUILD"))
	if webDir == "" {
		t.Skip("set TEAM_TEXT_WEB_BUILD to an isolated frontend build")
	}
	webDir, err := filepath.Abs(webDir)
	if err != nil {
		t.Fatal(err)
	}
	webDir, err = filepath.EvalSymlinks(webDir)
	if err != nil {
		t.Fatal(err)
	}
	productionDist, err := filepath.Abs(filepath.Join("..", "..", "..", "web", "dist"))
	if err != nil {
		t.Fatal(err)
	}
	if resolved, err := filepath.EvalSymlinks(productionDist); err == nil {
		productionDist = resolved
	}
	if relative, err := filepath.Rel(productionDist, webDir); err == nil && relative != ".." && !strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
		t.Fatal("TEAM_TEXT_WEB_BUILD must not point into web/dist")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)

	var calls atomic.Int32
	requests := make(chan map[string]any, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" {
			t.Errorf("unexpected synthetic model request: %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
			return
		}
		var request map[string]any
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		select {
		case requests <- request:
		default:
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"这是隔离模型返回的文本。"}}]}`))
	}))
	t.Cleanup(upstream.Close)

	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		if err := rt.Close(ctx); err != nil {
			t.Errorf("close synthetic runtime: %v", err)
		}
	})
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	teams := team.New(rt.db)
	group, err := teams.Create(owner.ID, "浏览器文本团队")
	if err != nil {
		t.Fatal(err)
	}
	principal := team.Principal{WorkspaceID: owner.ID}
	if _, _, err := teams.GrantPoints(group.ID, principal, "fixture-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := teams.Invite(group.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invite, "text-editor", "文本测试", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	config, err := json.Marshal(map[string]any{"textModel": "fixture::text-default", "channels": []any{map[string]any{
		"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-key", "apiFormat": "openai",
		"models": []string{"text-default", "text-choice", "text-unpriced"}, "modelProfiles": []any{
			map[string]any{"model": "text-default", "capability": "text", "protocol": "chat-completion"},
			map[string]any{"model": "text-choice", "capability": "text", "protocol": "chat-completion"},
			map[string]any{"model": "text-unpriced", "capability": "text", "protocol": "chat-completion"},
		},
	}}})
	if err != nil {
		t.Fatal(err)
	}
	if err := rt.service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(rt.db).SaveTextRates(0, []points.TextRate{
		{ModelKey: "fixture::text-default", PointsPerCall: 3, MaxOutputTokens: 100},
		{ModelKey: "fixture::text-choice", PointsPerCall: 7, MaxOutputTokens: 100},
	}, owner.ID); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	document := json.RawMessage(`{"id":"text-browser-canvas","title":"团队文本浏览器","revision":0,"nodes":[{"id":"text-node","type":"text","title":"文本生成","position":{"x":380,"y":80},"width":300,"height":240,"metadata":{"composerContent":"写一个小故事","prompt":"写一个小故事","model":"fixture::text-default"}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	fixtureToken := make([]byte, 16)
	if _, err := rand.Read(fixtureToken); err != nil {
		t.Fatal(err)
	}
	fixtureKey := hex.EncodeToString(fixtureToken)
	teamHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/__fixture__/snapshot" {
			teamHandler.ServeHTTP(w, r)
			return
		}
		if r.Method != http.MethodGet {
			w.WriteHeader(http.StatusMethodNotAllowed)
			return
		}
		if r.Header.Get("X-Team-Text-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		var chargeCount int64
		var account model.TeamPointAccount
		if err := rt.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&chargeCount).Error; err != nil {
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil {
			w.WriteHeader(http.StatusInternalServerError)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"calls": calls.Load(), "charges": chargeCount, "balance": account.Balance})
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 150*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-text-real.browser.test.mjs")
	command.Dir = filepath.Join("..", "..", "..", "web")
	command.Env = append(os.Environ(), "TEAM_TEXT_BROWSER_ORIGIN=http://"+rt.teamListener.Addr().String(), "TEAM_TEXT_BROWSER_TEAM_ID="+group.ID, "TEAM_TEXT_BROWSER_FIXTURE_KEY="+fixtureKey)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("team text browser: %v\n%s", err, output)
	}
	t.Log(string(output))
	if calls.Load() != 1 {
		t.Fatalf("synthetic upstream calls = %d", calls.Load())
	}
	select {
	case request := <-requests:
		messages, err := json.Marshal(request["messages"])
		if err != nil || request["model"] != "text-choice" || request["max_tokens"] != float64(100) || string(messages) != `[{"content":"写一个小故事","role":"user"}]` {
			t.Fatalf("synthetic model request = %v", request)
		}
	default:
		t.Fatal("synthetic model did not receive a request")
	}
	var charges []model.TeamGenerationCharge
	if err := rt.db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil {
		t.Fatal(err)
	}
	if len(charges) != 1 || charges[0].Kind != "text" || charges[0].ModelKey != "fixture::text-choice" || charges[0].Points != 7 || charges[0].Status != "settled" {
		t.Fatalf("synthetic charges = %+v", charges)
	}
	var submission model.TeamTextSubmission
	if err := rt.db.First(&submission, "task_id = ?", charges[0].TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if submission.State != model.TeamTextReceived || submission.MaxOutputTokens != 100 {
		t.Fatalf("synthetic submission state=%s max=%d", submission.State, submission.MaxOutputTokens)
	}
	var account model.TeamPointAccount
	if err := rt.db.First(&account, "team_id = ?", group.ID).Error; err != nil {
		t.Fatal(err)
	}
	if account.Balance != 93 {
		t.Fatalf("synthetic account balance = %d", account.Balance)
	}
	raw, err := rt.service.CanvasService().UserCanvasProject(group.ID, "text-browser-canvas")
	if err != nil {
		t.Fatal(err)
	}
	var saved struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				TaskID  string `json:"taskId"`
				Content string `json:"content"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &saved); err != nil {
		t.Fatal(err)
	}
	if len(saved.Nodes) != 1 || saved.Nodes[0].ID != "text-node" || saved.Nodes[0].Metadata.TaskID != charges[0].TaskID || saved.Nodes[0].Metadata.Content != "这是隔离模型返回的文本。" {
		t.Fatal("synthetic canvas result not persisted on the original node")
	}
}

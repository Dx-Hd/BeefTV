package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamActionBoardBrowser(t *testing.T) {
	bundlePath := os.Getenv("TEAM_ACTION_BOARD_BROWSER_BUNDLE")
	if bundlePath == "" {
		t.Skip("isolated browser bundle not configured")
	}
	bundle, err := os.ReadFile(bundlePath)
	if err != nil {
		t.Fatal(err)
	}
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	t.Setenv("CANVAS_WORKER_CONCURRENCY", "4")
	t.Setenv("CANVAS_CHANNEL_CONCURRENCY", "4")
	requests := make(chan map[string]any, 4)
	allowed := make(chan struct{})
	var releaseOnce sync.Once
	release := func() { releaseOnce.Do(func() { close(allowed) }) }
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
		select {
		case <-allowed:
		case <-r.Context().Done():
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	defer release()
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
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
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	owner := team.Principal{WorkspaceID: "owner"}
	group, err := members.Create("owner", "fixture")
	if err != nil {
		t.Fatal(err)
	}
	join := func(name, role string) (model.TeamMember, string) {
		t.Helper()
		_, invitation, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invitation, name, name, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	editor, editorToken := join("editor", team.RoleEditor)
	_, otherToken := join("other", team.RoleEditor)
	viewer, viewerToken := join("viewer", team.RoleViewer)
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	for _, id := range []string{"action-canvas", "conflict-canvas", "ui-canvas"} {
		document := fmt.Sprintf(`{"id":%q,"title":"动作拆分 %s","revision":0,"nodes":[{"id":"script","type":"script","title":"分镜","position":{"x":80,"y":60},"width":920,"height":360,"metadata":{"storyboard":{"rows":[{"id":"row-a","shotNumber":1,"durationSeconds":6,"plotDescription":"红色小船","videoMotionPrompt":"红色小船","characters":[],"assetBindings":[]},{"id":"row-b","shotNumber":2,"durationSeconds":6,"plotDescription":"蓝色天空","videoMotionPrompt":"蓝色天空","characters":[],"assetBindings":[]}],"visibleColumns":["shotNumber"],"referenceNodeIds":[]}}},{"id":"existing-board","type":"image","title":"动作板草稿","position":{"x":1120,"y":60},"width":720,"height":405,"metadata":{"workflowKind":"action_board","shotIndex":1,"status":"idle"}}],"connections":[{"id":"existing-edge","fromNodeId":"script","toNodeId":"existing-board","fromHandleId":"row:row-a"}]}`, id, id)
		if _, err := workspace.CreateCanvas(editorToken, json.RawMessage(document)); err != nil {
			t.Fatal(err)
		}
	}
	generation := team.NewGeneration(db, service, service.TaskService())
	api := TeamMemberHandler(members, pricing, workspace, generation, nil, "owner")
	mux := http.NewServeMux()
	mux.Handle("/api/team/", api)
	mux.HandleFunc("/app.js", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/javascript; charset=utf-8")
		_, _ = w.Write(bundle)
	})
	mux.HandleFunc("/fixture", func(w http.ResponseWriter, r *http.Request) {
		member, token := editor, editorToken
		if r.URL.Query().Get("role") == "viewer" {
			member, token = viewer, viewerToken
		}
		canvasID := "action-canvas"
		if r.URL.Query().Get("conflict") == "1" {
			canvasID = "conflict-canvas"
		}
		fixture, _ := json.Marshal(map[string]any{"token": token, "teamId": member.TeamID, "memberId": member.ID, "role": member.Role, "canvasId": canvasID, "otherToken": otherToken})
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		_, _ = fmt.Fprintf(w, `<!doctype html><button id="generate">生成动作板</button><output id="status"></output><script>window.actionFixture=%s</script><script type="module" src="/app.js"></script>`, fixture)
	})
	server := httptest.NewServer(mux)
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	_, source, _, _ := runtime.Caller(0)
	driver, err := filepath.Abs(filepath.Join(filepath.Dir(source), "../../../web/test/fixtures/team-action-board-browser-driver.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 90*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", driver, server.URL)
	output, err := command.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("team action board browser fixture passed")) {
		t.Fatalf("isolated action board browser failed: %v\n%s", err, output)
	}
	seen := map[string]int{}
	sentPrompts := map[string]int{}
	for range 2 {
		select {
		case request := <-requests:
			if request["model"] != "image" || request["size"] != "1024x1024" || request["quality"] != "standard" || request["n"] != float64(1) {
				t.Fatalf("model request differs from confirmed quote: %+v", request)
			}
			prompt, _ := request["prompt"].(string)
			sentPrompts[prompt]++
			if !strings.Contains(prompt, "严格 3 列 4 行") {
				t.Fatalf("model did not receive action board prompt: %q", prompt)
			}
			if strings.Contains(prompt, "红色小船") {
				seen["first"]++
			}
			if strings.Contains(prompt, "蓝色天空") {
				seen["second"]++
			}
		case <-time.After(10 * time.Second):
			t.Fatal("missing fixture model request")
		}
	}
	if seen["first"] != 1 || seen["second"] != 1 || len(requests) != 0 {
		t.Fatalf("duplicate or incorrect model requests: %v extra=%d", seen, len(requests))
	}
	var tasks []model.Task
	if err := db.Where("user_id = ? AND project_id = ?", group.ID, "action-canvas").Find(&tasks).Error; err != nil || len(tasks) != 2 {
		t.Fatalf("wrong action board tasks: %d %v", len(tasks), err)
	}
	for _, task := range tasks {
		var input struct {
			Mode   string `json:"mode"`
			Prompt string `json:"prompt"`
			Config struct {
				Model   string `json:"model"`
				Size    string `json:"size"`
				Quality string `json:"quality"`
				Count   string `json:"count"`
			} `json:"config"`
		}
		if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Mode != "image" || input.Config.Model != "image" || input.Config.Size != "1024x1024" || input.Config.Quality != "standard" || input.Config.Count != "1" || input.Prompt != task.Prompt || sentPrompts[input.Prompt] != 1 {
			t.Fatalf("model prompt differs from admitted task prompt: task=%q input=%q model=%v err=%v", task.Prompt, input.Prompt, sentPrompts, err)
		}
		delete(sentPrompts, input.Prompt)
	}
	if len(sentPrompts) != 0 {
		t.Fatal("unexpected model prompts")
	}
	release()
	deadline := time.Now().Add(20 * time.Second)
	cursor := ""
	for {
		cursor, err = members.ReconcileBatch(context.Background(), cursor)
		if err != nil {
			t.Fatal(err)
		}
		var charges []model.TeamGenerationCharge
		if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil {
			t.Fatal(err)
		}
		if len(charges) == 2 && charges[0].Status == "settled" && charges[1].Status == "settled" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("action board charges did not settle: %+v", charges)
		}
		time.Sleep(100 * time.Millisecond)
	}
	if len(requests) != 0 {
		t.Fatalf("unexpected repeated model requests: %d", len(requests))
	}
	var receipts int64
	if err := db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", group.ID).Count(&receipts).Error; err != nil || receipts != 1 {
		t.Fatalf("wrong number of batch receipts: %d %v", receipts, err)
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 84 {
		t.Fatalf("wrong account balance: %+v %v", account.Account, err)
	}
	raw, err := workspace.Canvas(editorToken, "conflict-canvas")
	if err != nil {
		t.Fatal(err)
	}
	var canvas struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				WorkflowKind string `json:"workflowKind"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &canvas); err != nil {
		t.Fatal(err)
	}
	items := []team.GenerationBatchItem{}
	for _, node := range canvas.Nodes {
		if node.Metadata.WorkflowKind == "action_board" {
			items = append(items, team.GenerationBatchItem{NodeID: node.ID, Count: 1})
		}
	}
	if len(items) != 2 {
		t.Fatalf("missing conflict canvas action boards: %d", len(items))
	}
	makeRequest := func(operation string) team.GenerationBatchRequest {
		t.Helper()
		quote, err := generation.QuoteBatch(editorToken, "conflict-canvas", items)
		if err != nil || len(quote.Items) != 2 {
			t.Fatalf("quote action board drafts: %+v %v", quote, err)
		}
		request := team.GenerationBatchRequest{OperationID: operation, CanvasID: quote.CanvasID, CanvasRevision: quote.CanvasRevision}
		for _, item := range quote.Items {
			request.Items = append(request.Items, team.GenerationBatchItem{NodeID: item.Quote.NodeID, Count: item.Count, ConfigRevision: item.Quote.ConfigRevision, RateRevision: item.Quote.Pricing.RateRevision})
		}
		return request
	}
	staleConfig := makeRequest("stale-config")
	updatedConfig := bytes.Replace(config, []byte(`"apiKey":"fixture"`), []byte(`"apiKey":"changed-fixture"`), 1)
	if bytes.Equal(config, updatedConfig) {
		t.Fatal("fixture configuration did not change")
	}
	if err := service.SaveLocalModelConfig(updatedConfig); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(editorToken, staleConfig); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("changed model configuration accepted: %v", err)
	}
	staleRate := makeRequest("stale-rate")
	if _, err := pricing.SaveImageRates(staleRate.Items[0].RateRevision, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 9, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, err := generation.SubmitBatch(editorToken, staleRate); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("changed point rate accepted: %v", err)
	}
	account, err = members.PointAccount(group.ID, owner)
	var conflictTasks int64
	countErr := db.Model(&model.Task{}).Where("user_id = ? AND project_id = ?", group.ID, "conflict-canvas").Count(&conflictTasks).Error
	if err != nil || countErr != nil || account.Account.Balance != 84 || len(requests) != 0 || conflictTasks != 0 {
		t.Fatalf("stale quotes changed balance or sent a request: balance=%d requests=%d tasks=%d err=%v countErr=%v", account.Account.Balance, len(requests), conflictTasks, err, countErr)
	}
	if vite := os.Getenv("TEAM_ACTION_BOARD_UI_VITE"); vite != "" {
		origin, err := url.Parse(vite)
		if err != nil || origin.Scheme != "http" || origin.Hostname() != "127.0.0.1" || origin.Path != "" || origin.User != nil {
			t.Fatal("action board UI origin must be an isolated loopback server")
		}
		uiDriver, err := filepath.Abs(filepath.Join(filepath.Dir(source), "../../../web/test/fixtures/team-action-board-ui-driver.mjs"))
		if err != nil {
			t.Fatal(err)
		}
		uiCtx, uiCancel := context.WithTimeout(context.Background(), 150*time.Second)
		defer uiCancel()
		uiCommand := exec.CommandContext(uiCtx, "node", uiDriver, vite, server.URL, group.ID)
		uiOutput, err := uiCommand.CombinedOutput()
		if err != nil || !bytes.Contains(uiOutput, []byte("real action board canvas passed")) {
			t.Fatalf("real action board canvas failed: %v\n%s", err, uiOutput)
		}
		var uiCharges []model.TeamGenerationCharge
		if err := db.Where("team_id = ? AND canvas_id = ?", group.ID, "ui-canvas").Find(&uiCharges).Error; err != nil || len(uiCharges) != 2 {
			t.Fatalf("wrong UI action board charges: %d %v", len(uiCharges), err)
		}
		for _, charge := range uiCharges {
			if charge.Points != 9 {
				t.Fatalf("UI charge differs from confirmed quote: %+v", charge)
			}
		}
		account, err := members.PointAccount(group.ID, owner)
		if err != nil || account.Account.Balance != 66 {
			t.Fatalf("wrong UI action board balance: %+v %v", account.Account, err)
		}
	}
}

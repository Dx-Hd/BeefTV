package bootstrap

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/handler"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamBrowserBatchDelivery(t *testing.T) {
	vite := os.Getenv("TEAM_BROWSER_VITE_URL")
	if vite == "" {
		t.Skip("set TEAM_BROWSER_VITE_URL to run the isolated batch browser integration")
	}
	viteURL, err := url.Parse(vite)
	if err != nil || viteURL.Scheme != "http" || viteURL.Hostname() != "127.0.0.1" || viteURL.User != nil || viteURL.Path != "" || viteURL.RawQuery != "" || viteURL.Fragment != "" {
		t.Fatal("TEAM_BROWSER_VITE_URL must be an isolated loopback origin")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	requests := make(chan map[string]any, 6)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/generations" {
			http.NotFound(w, r)
			return
		}
		var body map[string]any
		if json.NewDecoder(r.Body).Decode(&body) != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- body
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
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
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "批量生成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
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
	server := httptest.NewServer(handler.TeamMemberHandler(teams, pricing, workspace, team.NewGeneration(db, service, service.TaskService()), nil, "owner"))
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	cmd := exec.Command("node", "--test", "test/team-generation-batch-integration.browser.test.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_BATCH_VITE="+vite, "TEAM_BATCH_BACKEND="+server.URL, "TEAM_BATCH_INVITE="+invitation)
	var output bytes.Buffer
	cmd.Stdout, cmd.Stderr = &output, &output
	if err := cmd.Run(); err != nil {
		t.Fatalf("batch browser failed: %v\n%s", err, output.String())
	}
	prompts := map[string]int{}
	for range 3 {
		select {
		case request := <-requests:
			if request["model"] != "image" || request["size"] != "1024x1024" || request["quality"] != "standard" || request["n"] != float64(1) {
				t.Fatalf("batch request differs from quote: %+v", request)
			}
			prompt, _ := request["prompt"].(string)
			prompts[prompt]++
		default:
			t.Fatal("batch request did not reach fixture provider")
		}
	}
	if prompts["批量图片一"] != 2 || prompts["批量图片二"] != 1 || len(requests) != 0 {
		t.Fatalf("batch provider calls differ: %v extra=%d", prompts, len(requests))
	}
	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 3 {
		t.Fatalf("wrong batch charge count: %+v %v", charges, err)
	}
	for _, charge := range charges {
		if charge.Status != "settled" || charge.Points != 8 || charge.APICostMicros != 400000 {
			t.Fatalf("wrong batch settlement: %+v", charge)
		}
	}
	var receipts int64
	if err := db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", group.ID).Count(&receipts).Error; err != nil || receipts != 1 {
		t.Fatalf("wrong batch receipt count: %d %v", receipts, err)
	}
	balance, err := teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 76 {
		t.Fatalf("batch balance: %+v %v", balance.Account, err)
	}

	_, storyInvite, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, storyToken, err := teams.Join(storyInvite, "story-editor", "分镜测试", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	document := json.RawMessage(`{"id":"story-canvas","title":"真实分镜画布","revision":0,"nodes":[{"id":"script","type":"script","title":"分镜脚本","position":{"x":80,"y":60},"width":1000,"height":620,"metadata":{"storyboard":{"rows":[{"id":"row-a","shotNumber":1,"durationSeconds":6,"plotDescription":"红色小船","imageGenerationPrompt":"红色小船","videoMotionPrompt":"红色小船","characters":[],"mustHave":[],"optionalDetails":[],"assetBindings":[],"status":"idle"},{"id":"row-b","shotNumber":2,"durationSeconds":6,"plotDescription":"蓝色天空","imageGenerationPrompt":"蓝色天空","videoMotionPrompt":"蓝色天空","characters":[],"mustHave":[],"optionalDetails":[],"assetBindings":[],"status":"idle"}],"visibleColumns":["shotNumber","durationSeconds","imageGenerationPrompt"],"referenceNodeIds":[]}}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(storyToken, document); err != nil {
		t.Fatal(err)
	}
	cmd = exec.Command("node", "--test", "test/team-generation-batch-integration.browser.test.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_BATCH_VITE="+vite, "TEAM_BATCH_BACKEND="+server.URL, "TEAM_BATCH_INVITE=", "TEAM_BATCH_STORY_TEAM="+group.ID)
	output.Reset()
	cmd.Stdout, cmd.Stderr = &output, &output
	if err := cmd.Run(); err != nil {
		t.Fatalf("storyboard browser failed: %v\n%s", err, output.String())
	}
	deadline := time.Now().Add(30 * time.Second)
	cursor := ""
	for {
		cursor, err = teams.ReconcileBatch(context.Background(), cursor)
		if err != nil {
			t.Fatalf("background team settlement failed: %v", err)
		}
		if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil {
			t.Fatal(err)
		}
		settled := 0
		for _, charge := range charges {
			if charge.Status == "settled" {
				settled++
			}
		}
		if len(charges) == 5 && settled == 5 {
			break
		}
		if time.Now().After(deadline) {
			var tasks []struct {
				ID, Status, Stage, ErrorCode string
				Attempts                     int
			}
			if err := db.Table("tasks").Select("id, status, stage, error_code, attempts").Where("user_id = ?", group.ID).Find(&tasks).Error; err != nil {
				t.Fatalf("storyboard charges did not settle; task state unavailable: %v", err)
			}
			t.Fatalf("storyboard charges did not settle: %+v tasks=%+v", charges, tasks)
		}
		time.Sleep(100 * time.Millisecond)
	}
	storyPrompts := map[string]int{}
	for range 2 {
		select {
		case request := <-requests:
			if request["model"] != "image" || request["size"] != "1024x1024" || request["quality"] != "standard" || request["n"] != float64(1) {
				t.Fatalf("storyboard request differs from quote: %+v", request)
			}
			prompt, _ := request["prompt"].(string)
			storyPrompts[prompt]++
		default:
			t.Fatal("storyboard request did not reach fixture provider")
		}
	}
	if storyPrompts["红色小船"] != 1 || storyPrompts["蓝色天空"] != 1 || len(requests) != 0 {
		t.Fatalf("storyboard provider calls differ: %v extra=%d", storyPrompts, len(requests))
	}
	if err := db.Model(&model.TeamGenerationBatch{}).Where("team_id = ?", group.ID).Count(&receipts).Error; err != nil || receipts != 2 {
		t.Fatalf("wrong batch receipt count after storyboard: %d %v", receipts, err)
	}
	balance, err = teams.PointAccount(group.ID, owner)
	if err != nil || balance.Account.Balance != 60 {
		t.Fatalf("storyboard balance: %+v %v", balance.Account, err)
	}
}

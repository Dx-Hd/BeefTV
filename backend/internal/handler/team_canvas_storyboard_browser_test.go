package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"image"
	"image/png"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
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

func TestTeamCanvasStoryboardBrowserWithSyntheticDatabase(t *testing.T) {
	gin.SetMode(gin.TestMode)
	frontend := os.Getenv("TEAM_UNIFIED_FIXTURE_URL")
	if frontend == "" {
		t.Skip("isolated frontend fixture not configured")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		if r.Method != http.MethodPost {
			t.Errorf("unexpected fake model request")
		}
		var body struct {
			Messages []struct {
				Content string `json:"content"`
			} `json:"messages"`
		}
		if err := json.NewDecoder(r.Body).Decode(&body); err != nil || len(body.Messages) != 1 || !strings.Contains(body.Messages[0].Content, "合成素材正文") || (!strings.Contains(body.Messages[0].Content, "@图片1") && !strings.Contains(body.Messages[0].Content, "@[node:image]")) || !strings.Contains(body.Messages[0].Content, `"label":"图片1"`) || !strings.Contains(body.Messages[0].Content, `"label":"绘图1"`) || !strings.Contains(body.Messages[0].Content, `"label":"角色1"`) || !strings.Contains(body.Messages[0].Content, "合成雨伞") || !strings.Contains(body.Messages[0].Content, "合成主角") || strings.Contains(body.Messages[0].Content, "synthetic-shape") {
			t.Errorf("fake model did not receive safe team reference descriptions: %v", err)
		}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": `{"title":"合成","rows":[{"durationSeconds":5,"plotDescription":"临时模型镜头"}]}`}}}})
	}))
	t.Cleanup(upstream.Close)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "browser.sqlite")})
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
	members := team.New(db)
	group, err := members.Create("owner", "临时团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	_, invite, err := members.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invite, "fixture-editor", "临时编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	if _, err := workspace.CreateAsset(token, json.RawMessage(`{"id":"browser-text","kind":"text","title":"合成设定","coverUrl":"","tags":[],"data":{"content":"合成素材正文"}}`)); err != nil {
		t.Fatal(err)
	}
	var imageData bytes.Buffer
	if err := png.Encode(&imageData, image.NewRGBA(image.Rect(0, 0, 1, 1))); err != nil {
		t.Fatal(err)
	}
	image, _, err := local.ResourceService().Store(group.ID, "image", "fixture.png", "image/png", int64(imageData.Len()), 1, 1, 0, bytes.NewReader(imageData.Bytes()), nil)
	if err != nil {
		t.Fatal(err)
	}
	asset, _ := json.Marshal(map[string]any{"id": "browser-image", "kind": "image", "title": "合成雨伞", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + image.ID, "dataUrl": "/api/resources/" + image.ID + "/file", "width": 1, "height": 1, "bytes": image.Size, "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	character := model.Asset{ID: "browser-character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "browser-character-v1", Title: "小甲", PayloadJSON: `{"id":"browser-character","kind":"entity","title":"小甲"}`}
	version := model.AssetVersion{ID: "browser-character-v1", AssetID: character.ID, Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"合成主角"}`}
	if err := db.Create(&character).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&version).Error; err != nil {
		t.Fatal(err)
	}
	document := json.RawMessage(`{"id":"canvas","revision":0,"title":"临时分镜画布","nodes":[{"id":"script","type":"script","title":"分镜脚本","position":{"x":80,"y":60},"width":1000,"height":620,"metadata":{"model":"fixture::model","prompt":"合成剧情 @[asset:browser-text] @图片1 @绘图1 @角色1","composerContent":"合成剧情 @[asset:browser-text] @图片1 @绘图1 @角色1","storyboardShotCount":"1","storyboardShotDuration":"5","storyboard":{"rows":[],"visibleColumns":["shotNumber","durationSeconds","plotDescription"],"referenceNodeIds":[]}}},{"id":"style","type":"text","title":"项目画风","position":{"x":1200,"y":60},"width":300,"height":240,"metadata":{"workflowKind":"styleboard","stylePresetId":"animation","content":"合成动画风格"}}],"connections":[]}`)
	var graph map[string]any
	if err := json.Unmarshal(document, &graph); err != nil {
		t.Fatal(err)
	}
	graph["nodes"] = append(graph["nodes"].([]any),
		map[string]any{"id": "image", "type": "image", "title": "合成雨伞", "position": map[string]any{"x": 1200, "y": 400}, "width": 300, "height": 240, "metadata": map[string]any{"assetId": "browser-image", "storageKey": "resource:" + image.ID, "content": "/api/resources/" + image.ID + "/file", "prompt": "红色雨伞"}},
		map[string]any{"id": "draw", "type": "drawing", "title": "合成草图", "position": map[string]any{"x": 1550, "y": 400}, "width": 300, "height": 240, "metadata": map[string]any{"drawingId": "browser-drawing", "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}},
		map[string]any{"id": "person", "type": "text", "title": "小甲", "position": map[string]any{"x": 1550, "y": 50}, "width": 300, "height": 240, "metadata": map[string]any{"workflowKind": "character", "characterAssetId": character.ID, "characterVersionId": version.ID, "characterVersionPolicy": "current", "characterName": "小甲", "characterDefinition": map[string]any{"role": "合成主角"}}},
	)
	graph["connections"] = []any{map[string]any{"id": "image-edge", "fromNodeId": "image", "toNodeId": "script"}, map[string]any{"id": "draw-edge", "fromNodeId": "draw", "toNodeId": "script"}, map[string]any{"id": "person-edge", "fromNodeId": "person", "toNodeId": "script"}}
	document, _ = json.Marshal(graph)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.SaveDrawing(token, "canvas", "browser-drawing", json.RawMessage(`{"drawingId":"browser-drawing","revision":0,"engine":"excalidraw","snapshot":{"elements":[{"id":"synthetic-shape"}]},"shapeCount":1,"pageCount":1}`)); err != nil {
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
	text := media.WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(text)
	server := httptest.NewServer(TeamMemberHandler(members, rates, workspace, media, text, "owner"))
	t.Cleanup(server.Close)
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	web, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 120*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-canvas-auto-storyboard-sqlite.browser.test.mjs")
	command.Dir = web
	command.Env = append(os.Environ(), "TEAM_UNIFIED_FIXTURE_URL="+frontend, "STORYBOARD_SYNTHETIC_BACKEND="+server.URL, "STORYBOARD_SYNTHETIC_TEAM="+group.ID)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated browser: %v\n%s", err, output)
	}
	if calls.Load() != 1 {
		t.Fatalf("fake upstream calls=%d", calls.Load())
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 13 {
		t.Fatalf("balance=%d err=%v", account.Account.Balance, err)
	}
}

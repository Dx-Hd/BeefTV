package bootstrap

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/handler"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"
)

func TestTeamSpecialGenerationBrowserIntegration(t *testing.T) {
	if os.Getenv("TEAM_SPECIAL_BROWSER") != "1" {
		t.Skip("set TEAM_SPECIAL_BROWSER=1 for the isolated browser integration")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	files := map[string][]byte{}
	var filesMu sync.Mutex
	requests := make(chan map[string]any, 1)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/fixture/beeftv/references/"):
			data, err := io.ReadAll(r.Body)
			if err != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			filesMu.Lock()
			files[strings.TrimPrefix(r.URL.Path, "/fixture")] = data
			filesMu.Unlock()
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/beeftv/references/"):
			filesMu.Lock()
			data, ok := files[r.URL.Path]
			filesMu.Unlock()
			if !ok {
				http.NotFound(w, r)
				return
			}
			_, _ = w.Write(data)
		case r.Method == http.MethodPost && r.URL.Path == "/v1/video/generations":
			var request map[string]any
			if json.NewDecoder(r.Body).Decode(&request) != nil {
				w.WriteHeader(http.StatusBadRequest)
				return
			}
			requests <- request
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(http.StatusBadRequest)
			_, _ = w.Write([]byte(`{"error":{"code":"fixture_rejected","message":"fixture only"}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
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
	members := team.New(db)
	group, err := members.Create("owner", "合成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 1000, ""); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := members.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invitation, "fixture", "测试成员", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := referencestorage.Save(dir, referencestorage.Config{Enabled: true, Endpoint: upstream.URL, Bucket: "fixture", Region: "auto", AccessKeyID: "fixture", SecretAccessKey: "fixture", PublicBaseURL: upstream.URL}); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"videoModel": "fixture::video", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"video"}, "modelProfiles": []any{map[string]any{"model": "video", "capability": "video", "protocol": "newapi-channel-2"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	picture, _ := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
	ids := make([]string, 3)
	for i := range ids {
		data := append(append([]byte{}, picture...), byte(i))
		resource, err := service.ResourceService().UploadLocalFile(group.ID, fmt.Sprintf("fixture-%d.png", i), int64(len(data)), "image", 1, 1, 0, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		ids[i] = resource.ID
	}
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	asset, _ := json.Marshal(map[string]any{"id": "source-asset", "kind": "image", "title": "source", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + ids[0], "width": 1, "height": 1, "bytes": len(picture) + 1, "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	node := func(id, kind string, x int, metadata map[string]any) map[string]any {
		return map[string]any{"id": id, "type": kind, "title": id, "position": map[string]any{"x": x, "y": 0}, "width": 240, "height": 180, "metadata": metadata}
	}
	document := map[string]any{"id": "fixture-canvas", "title": "派生引用测试", "revision": 0, "nodes": []any{
		node("source", "image", 0, map[string]any{"status": "success", "assetId": "source-asset", "storageKey": "resource:" + ids[0], "content": "/api/team/resources/" + ids[0] + "/file", "mimeType": "image/png", "naturalWidth": 1, "naturalHeight": 1}),
		node("conversion", "media-conversion", 300, map[string]any{"status": "success", "storageKey": "resource:" + ids[1], "mediaConversion": map[string]any{"schemaVersion": 1, "operation": "grayscale", "status": "completed", "outputKind": "image", "sourceNodeId": "source", "sourceFingerprint": "pending-browser-fixture", "resultStorageKey": "resource:" + ids[1]}}),
		node("drawing", "drawing", 600, map[string]any{"drawingId": "fixture-drawing", "drawingEngine": "excalidraw", "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}),
		node("target", "video", 900, map[string]any{"model": "fixture::video", "seconds": "15", "vquality": "720p", "size": "16:9", "generateAudio": false}),
	}, "connections": []any{map[string]any{"id": "source-edge", "fromNodeId": "source", "toNodeId": "conversion"}, map[string]any{"id": "conversion-edge", "fromNodeId": "conversion", "toNodeId": "target"}, map[string]any{"id": "drawing-edge", "fromNodeId": "drawing", "toNodeId": "target"}}}
	raw, _ := json.Marshal(document)
	if _, err := workspace.CreateCanvas(token, raw); err != nil {
		t.Fatal(err)
	}
	drawing, _ := json.Marshal(map[string]any{"drawingId": "fixture-drawing", "engine": "excalidraw", "revision": 0, "snapshot": map[string]any{"elements": []any{map[string]any{"id": "shape"}}}, "shapeCount": 1, "pageCount": 1, "render": map[string]any{"resourceId": ids[2], "storageKey": "resource:" + ids[2], "pageId": "page", "width": 1, "height": 1, "mimeType": "image/png", "background": "white"}})
	if _, err := workspace.SaveDrawing(token, "fixture-canvas", "fixture-drawing", drawing); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, AllowImageReferences: true}}, "owner"); err != nil {
		t.Fatal(err)
	}
	server := httptest.NewServer(handler.TeamMemberHandler(members, pricing, workspace, team.NewGeneration(db, service, service.TaskService()), nil, "owner"))
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	cmd := exec.Command("node", "--test", "test/team-special-generation.e2e.mjs")
	cmd.Dir = filepath.Join("..", "..", "..", "web")
	cmd.Env = append(os.Environ(), "TEAM_SPECIAL_BACKEND="+server.URL, "TEAM_SPECIAL_TOKEN="+token)
	var output bytes.Buffer
	cmd.Stdout, cmd.Stderr = &output, &output
	if err := cmd.Run(); err != nil {
		t.Fatalf("special browser failed: %v\n%s", err, output.String())
	}
	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 1 {
		t.Fatalf("charges=%d err=%v", len(charges), err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charges[0].TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var admitted struct {
		Images []struct {
			ID         string `json:"id"`
			StorageKey string `json:"storageKey"`
		} `json:"referenceImages"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &admitted); err != nil || len(admitted.Images) != 2 || admitted.Images[0].ID != "conversion" || admitted.Images[0].StorageKey != "resource:"+ids[1] || admitted.Images[1].ID != "drawing" || admitted.Images[1].StorageKey != "resource:"+ids[2] {
		t.Fatalf("reference snapshot differs: %+v %v", admitted, err)
	}
	select {
	case request := <-requests:
		images, ok := request["image_urls"].([]any)
		if !ok || len(images) != 2 {
			t.Fatalf("fake provider references: %+v", request["image_urls"])
		}
		for index, sourceIndex := range []byte{1, 2} {
			expected := append(append([]byte{}, picture...), sourceIndex)
			digest := sha256.Sum256(expected)
			resourcePath := fmt.Sprintf("/beeftv/references/%x", digest)
			filesMu.Lock()
			stored := append([]byte(nil), files[resourcePath]...)
			filesMu.Unlock()
			if images[index] != upstream.URL+resourcePath || !bytes.Equal(stored, expected) {
				t.Fatalf("fake provider reference %d did not match frozen bytes", index)
			}
		}
	case <-time.After(15 * time.Second):
		t.Fatal("fake provider was not reached")
	}
}

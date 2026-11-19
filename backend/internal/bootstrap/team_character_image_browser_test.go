package bootstrap

import (
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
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

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
)

func TestTeamCharacterImageBrowserIsolated(t *testing.T) {
	webDir := os.Getenv("TEAM_CHARACTER_WEB_BUILD")
	root := os.Getenv("TEAM_CHARACTER_RUN_DIR")
	if webDir == "" || root == "" {
		t.Skip("isolated character browser build and run directory are required")
	}
	root, err := filepath.Abs(root)
	if err != nil {
		t.Fatal(err)
	}
	dataDir := t.TempDir()
	for _, path := range []string{dataDir, webDir} {
		absolute, err := filepath.Abs(path)
		if err != nil {
			t.Fatal(err)
		}
		relative, err := filepath.Rel(root, absolute)
		if err != nil || relative == "." || relative == ".." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
			t.Fatal("test data or frontend build is outside the isolated run directory")
		}
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	type request struct {
		Prompt string   `json:"prompt"`
		Images [][]byte `json:"-"`
		Error  string   `json:"error,omitempty"`
	}
	var mu sync.Mutex
	requests := make([]request, 0)
	singleGate, batchGate := make(chan struct{}), make(chan struct{})
	var singleOnce, batchOnce sync.Once
	releaseSingle := func() { singleOnce.Do(func() { close(singleGate) }) }
	releaseBatch := func() { batchOnce.Do(func() { close(batchGate) }) }
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		captured := request{}
		if r.Method != http.MethodPost || r.URL.Path != "/v1/images/edits" {
			captured.Error = "unexpected synthetic upstream path"
		} else if reader, err := r.MultipartReader(); err != nil {
			captured.Error = err.Error()
		} else {
			for {
				part, err := reader.NextPart()
				if errors.Is(err, io.EOF) {
					break
				}
				if err != nil {
					captured.Error = err.Error()
					break
				}
				data, err := io.ReadAll(io.LimitReader(part, 4<<20))
				if err != nil {
					captured.Error = err.Error()
					break
				}
				switch part.FormName() {
				case "image":
					captured.Images = append(captured.Images, data)
				case "prompt":
					captured.Prompt = string(data)
				}
			}
		}
		mu.Lock()
		requests = append(requests, captured)
		mu.Unlock()
		gate := singleGate
		if strings.HasPrefix(captured.Prompt, "批量 ") {
			gate = batchGate
		}
		select {
		case <-gate:
		case <-r.Context().Done():
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	t.Cleanup(releaseSingle)
	t.Cleanup(releaseBatch)
	rt, err := Open(context.Background(), Config{DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() {
		releaseSingle()
		releaseBatch()
		_ = rt.Close(context.Background())
	})
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	teams := team.New(rt.db)
	principal := team.Principal{WorkspaceID: owner.ID}
	group, err := teams.Create(owner.ID, "角色图片验收团队")
	if err != nil {
		t.Fatal(err)
	}
	_, invitation, err := teams.Invite(group.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := teams.Join(invitation, "character-editor", "角色编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, principal, "fixture-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-only", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := rt.service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(rt.db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 8}}}}, owner.ID); err != nil {
		t.Fatal(err)
	}
	store := func(name string, shade uint8) (*model.Resource, []byte) {
		t.Helper()
		picture := image.NewRGBA(image.Rect(0, 0, 2, 2))
		picture.Set(0, 0, color.RGBA{R: shade, A: 255})
		var encoded bytes.Buffer
		if err := png.Encode(&encoded, picture); err != nil {
			t.Fatal(err)
		}
		data := append([]byte(nil), encoded.Bytes()...)
		resource, err := rt.service.ResourceService().UploadLocalFile(group.ID, name+".png", int64(len(data)), "image", 2, 2, 0, bytes.NewReader(data))
		if err != nil {
			t.Fatal(err)
		}
		return resource, data
	}
	plain, plainBytes := store("plain", 10)
	old, oldBytes := store("old", 30)
	current, currentBytes := store("current", 50)
	for _, row := range []any{
		&model.Asset{ID: "character", UserID: group.ID, Kind: "entity", Category: model.AssetCategoryCharacter, Status: model.AssetVersionStatusConfirmed, PrimaryVersionID: "character-current", Title: "林岚"},
		&model.AssetVersion{ID: "character-old", AssetID: "character", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"旧版角色设定"}`},
		&model.AssetVersion{ID: "character-current", AssetID: "character", Version: 2, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"role":"当前角色设定"}`},
		&model.AssetRepresentation{ID: "old-appearance", TaskID: "old-task", AssetVersionID: "character-old", ResourceID: old.ID, Role: "primary", MediaType: "image"},
		&model.AssetRepresentation{ID: "current-appearance", TaskID: "current-task", AssetVersionID: "character-current", ResourceID: current.ID, Role: "primary", MediaType: "image"},
	} {
		if err := rt.db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	workspace := team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	asset, _ := json.Marshal(map[string]any{"id": "plain-asset", "kind": "image", "title": "普通参考图", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + plain.ID, "width": 2, "height": 2, "bytes": len(plainBytes), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	for _, fixture := range []struct {
		id, title, prompt, policy string
		count                     int
	}{
		{"character-single", "单次角色图片", "单次 @角色1 在 @图片1", "pinned", 1},
		{"character-batch", "批量角色图片", "批量 @[node:character-node] 在 @图片1", "current", 2},
	} {
		nodes := []any{
			map[string]any{"id": "character-node", "type": "text", "title": "林岚", "position": map[string]int{"x": 20, "y": 30}, "width": 180, "height": 140, "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character", "characterVersionId": "character-old", "characterVersionPolicy": fixture.policy, "characterName": "林岚"}},
			map[string]any{"id": "plain", "type": "image", "title": "普通参考图", "position": map[string]int{"x": 20, "y": 220}, "width": 180, "height": 140, "metadata": map[string]any{"assetId": "plain-asset", "storageKey": "resource:" + plain.ID, "content": "/api/team/resources/" + plain.ID + "/file", "status": "success"}},
			map[string]any{"id": "target", "type": "image", "title": "图片生成", "position": map[string]int{"x": 350, "y": 120}, "width": 300, "height": 240, "metadata": map[string]any{"composerContent": fixture.prompt, "prompt": fixture.prompt, "model": "fixture::image", "count": fixture.count}},
		}
		document, _ := json.Marshal(map[string]any{"id": fixture.id, "title": fixture.title, "revision": 0, "nodes": nodes, "connections": []any{map[string]any{"id": "character-edge", "fromNodeId": "character-node", "toNodeId": "target"}, map[string]any{"id": "plain-edge", "fromNodeId": "plain", "toNodeId": "target"}}})
		if _, err := workspace.CreateCanvas(token, document); err != nil {
			t.Fatal(err)
		}
	}
	key := make([]byte, 16)
	if _, err := rand.Read(key); err != nil {
		t.Fatal(err)
	}
	fixtureKey := hex.EncodeToString(key)
	teamHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/__character_image_fixture__/") {
			teamHandler.ServeHTTP(w, r)
			return
		}
		if r.Header.Get("X-Character-Image-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/__character_image_fixture__/snapshot":
			var charges []model.TeamGenerationCharge
			var account model.TeamPointAccount
			var reserves int64
			if rt.db.Where("team_id = ?", group.ID).Order("created_at").Find(&charges).Error != nil || rt.db.First(&account, "team_id = ?", group.ID).Error != nil || rt.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", group.ID, "reserve").Count(&reserves).Error != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			mu.Lock()
			defer mu.Unlock()
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"charges": charges, "balance": account.Balance, "reserves": reserves, "requests": requests})
		case r.Method == http.MethodPost && r.URL.Path == "/__character_image_fixture__/release-single":
			releaseSingle()
			w.WriteHeader(http.StatusNoContent)
		case r.Method == http.MethodPost && r.URL.Path == "/__character_image_fixture__/release-batch":
			releaseBatch()
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "--test", "test/team-character-image-real.browser.test.mjs")
	command.Dir = filepath.Join("..", "..", "..", "web")
	command.Env = append(os.Environ(), "TEAM_CHARACTER_ORIGIN=http://"+rt.teamListener.Addr().String(), "TEAM_CHARACTER_TEAM="+group.ID, "TEAM_CHARACTER_FIXTURE_KEY="+fixtureKey)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated character browser failed: %v\n%s", err, output)
	}
	t.Log(string(output))
	var charges []model.TeamGenerationCharge
	if err := rt.db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 3 {
		t.Fatalf("unexpected charges: %d %v", len(charges), err)
	}
	for _, charge := range charges {
		if charge.Status != "settled" || charge.Points != 8 || len(charge.MediaCharacterProofHash) != 64 {
			t.Fatalf("character charge was not settled with its proof: status=%s points=%d", charge.Status, charge.Points)
		}
		var task model.Task
		if err := rt.db.First(&task, "id = ?", charge.TaskID).Error; err != nil || task.Status != model.TaskStatusSucceeded {
			t.Fatalf("character task was not completed: status=%s err=%v", task.Status, err)
		}
	}
	mu.Lock()
	defer mu.Unlock()
	if len(requests) != 3 {
		t.Fatalf("expected exactly three synthetic upstream requests, got %d", len(requests))
	}
	var singles, batches int
	for _, sent := range requests {
		expected := currentBytes
		if strings.HasPrefix(sent.Prompt, "单次 ") {
			singles++
			expected = oldBytes
		} else if strings.HasPrefix(sent.Prompt, "批量 ") {
			batches++
		} else {
			t.Fatalf("unexpected synthetic prompt: %q", sent.Prompt)
		}
		if sent.Error != "" || len(sent.Images) != 2 || !bytes.Equal(sent.Images[0], plainBytes) || !bytes.Equal(sent.Images[1], expected) || !strings.Contains(sent.Prompt, "@图片2 在 @图片1") {
			t.Fatalf("synthetic upstream received mismatched references: prompt=%q images=%d error=%s", sent.Prompt, len(sent.Images), sent.Error)
		}
	}
	if singles != 1 || batches != 2 {
		t.Fatalf("unexpected synthetic request counts: single=%d batch=%d", singles, batches)
	}
}

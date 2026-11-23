package bootstrap

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"image"
	"image/color"
	"image/png"
	"io"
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

type unifiedMaskRequest struct {
	prompt string
	image  []byte
	mask   []byte
}

func TestTeamUnifiedMaskBrowser(t *testing.T) {
	vite := os.Getenv("TEAM_UNIFIED_MASK_UI_VITE")
	if vite == "" {
		t.Skip("isolated browser frontend not configured")
	}
	origin, err := url.Parse(vite)
	if err != nil || origin.Scheme != "http" || origin.Hostname() != "127.0.0.1" || origin.Path != "" || origin.User != nil {
		t.Fatal("browser frontend must use a loopback server")
	}
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	if physical := os.Getenv("TEAM_UNIFIED_MASK_PHYSICAL_TMP"); physical != "" {
		t.Setenv("TEMP", physical)
		t.Setenv("TMP", physical)
		t.Setenv("TMPDIR", physical)
	}

	img := image.NewNRGBA(image.Rect(0, 0, 16, 16))
	for y := 0; y < 16; y++ {
		for x := 0; x < 16; x++ {
			img.SetNRGBA(x, y, color.NRGBA{R: uint8(x * 10), G: uint8(y * 10), B: 80, A: 255})
		}
	}
	var imageBytes bytes.Buffer
	if err := png.Encode(&imageBytes, img); err != nil {
		t.Fatal(err)
	}
	requests := make(chan unifiedMaskRequest, 2)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/images/edits" || r.Method != http.MethodPost || r.ParseMultipartForm(2<<20) != nil {
			http.Error(w, "unexpected synthetic request", http.StatusBadRequest)
			return
		}
		defer r.MultipartForm.RemoveAll()
		readFile := func(name string) ([]byte, error) {
			file, _, err := r.FormFile(name)
			if err != nil {
				return nil, err
			}
			defer file.Close()
			return io.ReadAll(file)
		}
		source, sourceErr := readFile("image")
		mask, maskErr := readFile("mask")
		if sourceErr != nil || maskErr != nil {
			http.Error(w, "missing synthetic image or mask", http.StatusBadRequest)
			return
		}
		requests <- unifiedMaskRequest{prompt: r.FormValue("prompt"), image: source, mask: mask}
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []any{map[string]any{"b64_json": base64.StdEncoding.EncodeToString(imageBytes.Bytes())}}})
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
	members := team.New(db)
	group, err := members.Create("owner", "mask-fixture")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	_, invitation, err := members.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invitation, "editor", "editor", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::gpt-image-fixture", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"gpt-image-fixture"}, "modelProfiles": []any{map[string]any{"model": "gpt-image-fixture", "capability": "image", "protocol": "openai-image"}}}}})
	if err := service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::gpt-image-fixture", Size: "1024x1024", Quality: "medium", PointsPerImage: 8, AdvancedRates: []points.ImageAdvancedRate{{ReferenceImages: 1, HasMask: true, PointsPerImage: 16}}}}, "owner"); err != nil {
		t.Fatal(err)
	}
	key := "users/" + group.ID + "/image/source.png"
	path := filepath.Join(dir, "resources", filepath.FromSlash(key))
	if err := os.MkdirAll(filepath.Dir(path), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, imageBytes.Bytes(), 0600); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Resource{ID: "source", UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: key, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(imageBytes.Len()), Width: 16, Height: 16}).Error; err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	asset, _ := json.Marshal(map[string]any{"id": "asset-source", "kind": "image", "title": "测试原图", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:source", "mimeType": "image/png", "bytes": imageBytes.Len(), "width": 16, "height": 16}})
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	for _, item := range []struct{ id, title string }{{"mask-cancel", "蒙版取消画布"}, {"mask-success", "蒙版确认画布"}} {
		document, _ := json.Marshal(map[string]any{"id": item.id, "revision": 0, "title": item.title, "nodes": []any{map[string]any{"id": "source", "type": "image", "title": "测试原图", "position": map[string]any{"x": 100, "y": 100}, "width": 320, "height": 320, "metadata": map[string]any{"storageKey": "resource:source", "assetId": "asset-source", "status": "success"}}}, "connections": []any{}})
		if _, err := workspace.CreateCanvas(token, document); err != nil {
			t.Fatal(err)
		}
	}
	mux := http.NewServeMux()
	mux.Handle("/api/team/", handler.TeamMemberHandler(members, pricing, workspace, team.NewGeneration(db, service, service.TaskService()), nil, "owner"))
	server := httptest.NewServer(mux)
	t.Cleanup(server.Close)
	service.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = service.StopWorker(ctx)
	})
	ctx, cancel := context.WithTimeout(context.Background(), 180*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", "test/fixtures/team-unified-mask-ui-driver.mjs", vite, server.URL, group.ID)
	command.Dir = filepath.Join("..", "..", "..", "web")
	output, err := command.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("unified mask canvas passed")) {
		t.Fatalf("unified mask browser failed: %v\n%s", err, output)
	}
	select {
	case request := <-requests:
		if !bytes.Equal(request.image, imageBytes.Bytes()) || request.prompt != "只修改蒙版透明区域，其他区域保持不变。替换选中区域" {
			t.Fatalf("unexpected upstream source or prompt: %q", request.prompt)
		}
		mask, err := png.Decode(bytes.NewReader(request.mask))
		if err != nil || mask.Bounds().Dx() != 16 || mask.Bounds().Dy() != 16 {
			t.Fatalf("invalid upstream mask: %v", err)
		}
		_, _, _, alpha := mask.At(8, 8).RGBA()
		if alpha != 0 {
			t.Fatal("painted mask area is not transparent")
		}
	default:
		t.Fatal("confirmed operation did not reach the upstream")
	}
	select {
	case <-requests:
		t.Fatal("unexpected extra upstream request")
	default:
	}
	var charges []model.TeamGenerationCharge
	if err := db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 1 || charges[0].Status != "settled" || charges[0].Points != 16 || !charges[0].HasMask || charges[0].CanvasID != "mask-success" {
		t.Fatalf("incorrect mask charges: %+v; err=%v", charges, err)
	}
	var document struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				TaskID          string `json:"taskId"`
				StorageKey      string `json:"storageKey"`
				AssetID         string `json:"assetId"`
				ImageMaskNodeID string `json:"imageMaskNodeId"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	raw, err := workspace.Canvas(token, "mask-success")
	if err != nil || json.Unmarshal(raw, &document) != nil {
		t.Fatalf("read saved mask canvas: %v", err)
	}
	maskID, resultBound := "", false
	for _, node := range document.Nodes {
		if node.ID == charges[0].NodeID && node.Metadata.TaskID == charges[0].TaskID && node.Metadata.StorageKey != "" && node.Metadata.AssetID != "" {
			maskID, resultBound = node.Metadata.ImageMaskNodeID, true
		}
	}
	maskBound := false
	for _, node := range document.Nodes {
		if node.ID == maskID && node.Metadata.StorageKey != "" && node.Metadata.AssetID != "" {
			maskBound = true
		}
	}
	if !resultBound || maskID == "" || !maskBound {
		t.Fatalf("saved canvas lacks bound result or mask: %+v", document)
	}
}

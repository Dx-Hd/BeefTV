package bootstrap

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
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

func TestTeamEmotionBrowser(t *testing.T) {
	vite := os.Getenv("TEAM_EMOTION_UI_VITE")
	if vite == "" {
		t.Skip("isolated browser frontend not configured")
	}
	origin, err := url.Parse(vite)
	if err != nil || origin.Scheme != "http" || origin.Hostname() != "127.0.0.1" || origin.Path != "" || origin.User != nil {
		t.Fatal("frontend must use loopback")
	}
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	if physical := os.Getenv("TEAM_EMOTION_PHYSICAL_TMP"); physical != "" {
		t.Setenv("TEMP", physical)
		t.Setenv("TMP", physical)
		t.Setenv("TMPDIR", physical)
	}

	source := image.NewNRGBA(image.Rect(0, 0, 128, 128))
	generated := image.NewNRGBA(image.Rect(0, 0, 128, 128))
	for y := 0; y < 128; y++ {
		for x := 0; x < 128; x++ {
			source.SetNRGBA(x, y, color.NRGBA{R: 40, G: 60, B: 90, A: 255})
			generated.SetNRGBA(x, y, color.NRGBA{R: 230, G: 35, B: 35, A: 255})
		}
	}
	var sourceBytes, generatedBytes bytes.Buffer
	if err := png.Encode(&sourceBytes, source); err != nil {
		t.Fatal(err)
	}
	if err := png.Encode(&generatedBytes, generated); err != nil {
		t.Fatal(err)
	}
	requests := make(chan int, 2)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/images/edits" || r.Method != http.MethodPost || r.ParseMultipartForm(8<<20) != nil {
			http.Error(w, "unexpected synthetic request", http.StatusBadRequest)
			return
		}
		defer r.MultipartForm.RemoveAll()
		files := r.MultipartForm.File["image"]
		files = append(files, r.MultipartForm.File["image[]"]...)
		if len(files) != 2 {
			http.Error(w, "expected two references", http.StatusBadRequest)
			return
		}
		crop, cropErr := files[0].Open()
		character, characterErr := files[1].Open()
		if cropErr != nil || characterErr != nil {
			if cropErr == nil {
				_ = crop.Close()
			}
			if characterErr == nil {
				_ = character.Close()
			}
			http.Error(w, "cannot read references", http.StatusBadRequest)
			return
		}
		_, cropErr = png.DecodeConfig(crop)
		_, characterErr = jpeg.DecodeConfig(character)
		_ = crop.Close()
		_ = character.Close()
		if cropErr != nil || characterErr != nil {
			http.Error(w, "reference order must be crop PNG then character JPEG", http.StatusBadRequest)
			return
		}
		requests <- len(files)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{"data": []any{map[string]any{"b64_json": base64.StdEncoding.EncodeToString(generatedBytes.Bytes())}}})
	}))
	t.Cleanup(upstream.Close)
	dir := t.TempDir()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(dir, "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err = database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err = database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err = db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("owner", "emotion-fixture")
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
	if _, _, err = members.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::gpt-image-fixture", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture", "models": []string{"gpt-image-fixture"}, "modelProfiles": []any{map[string]any{"model": "gpt-image-fixture", "capability": "image", "protocol": "openai-image"}}}}})
	if err = service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	var rates []points.ImageRate
	for _, size := range []string{"1024x1024", "1024x1536", "1536x1024"} {
		for _, quality := range []string{"high", "medium"} {
			rates = append(rates, points.ImageRate{ModelKey: "fixture::gpt-image-fixture", Size: size, Quality: quality, PointsPerImage: 8, AllowReferenceImage: true, ReferenceRates: []points.ImageReferenceRate{{ReferenceImages: 2, PointsPerImage: 15}}, AdvancedRates: []points.ImageAdvancedRate{{ReferenceImages: 2, HasMask: true, PointsPerImage: 16}}})
		}
	}
	pricing := points.New(db)
	if _, err = pricing.SaveImageRates(0, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	key := "users/" + group.ID + "/image/source.png"
	path := filepath.Join(dir, "resources", filepath.FromSlash(key))
	if err = os.MkdirAll(filepath.Dir(path), 0700); err != nil {
		t.Fatal(err)
	}
	if err = os.WriteFile(path, sourceBytes.Bytes(), 0600); err != nil {
		t.Fatal(err)
	}
	if err = db.Create(&model.Resource{ID: "source", UserID: group.ID, Kind: "image", Provider: "local", ObjectKey: key, MimeType: "image/png", Status: model.ResourceStatusReady, Size: int64(sourceBytes.Len()), Width: 128, Height: 128}).Error; err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	asset, _ := json.Marshal(map[string]any{"id": "asset-source", "kind": "image", "title": "测试原图", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:source", "mimeType": "image/png", "bytes": sourceBytes.Len(), "width": 128, "height": 128}})
	if _, err = workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	for _, item := range []struct{ id, title string }{{"emotion-cancel", "表情取消画布"}, {"emotion-success", "表情确认画布"}} {
		document, _ := json.Marshal(map[string]any{"id": item.id, "revision": 0, "title": item.title, "nodes": []any{map[string]any{"id": "source", "type": "image", "title": "测试原图", "position": map[string]any{"x": 100, "y": 100}, "width": 320, "height": 320, "metadata": map[string]any{"storageKey": "resource:source", "assetId": "asset-source", "status": "success", "naturalWidth": 128, "naturalHeight": 128}}}, "connections": []any{}})
		if _, err = workspace.CreateCanvas(token, document); err != nil {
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
	command := exec.CommandContext(ctx, "node", "test/fixtures/team-emotion-ui-driver.mjs", vite, server.URL, group.ID)
	command.Dir = filepath.Join("..", "..", "..", "web")
	output, err := command.CombinedOutput()
	if err != nil || !bytes.Contains(output, []byte("team emotion canvas passed")) {
		t.Fatalf("emotion browser failed: %v\n%s", err, output)
	}
	select {
	case <-requests:
	default:
		t.Fatal("confirmed operation did not reach upstream")
	}
	select {
	case <-requests:
		t.Fatal("duplicate upstream request")
	default:
	}
	var charges []model.TeamGenerationCharge
	if err = db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 1 || charges[0].Status != "settled" || charges[0].CanvasID != "emotion-success" {
		t.Fatalf("incorrect charges: %+v %v", charges, err)
	}
	var document struct {
		Nodes []struct {
			ID       string `json:"id"`
			Metadata struct {
				TaskID     string `json:"taskId"`
				StorageKey string `json:"storageKey"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	raw, err := workspace.Canvas(token, "emotion-success")
	if err != nil || json.Unmarshal(raw, &document) != nil {
		t.Fatalf("canvas read: %v", err)
	}
	var resultKey string
	for _, node := range document.Nodes {
		if node.Metadata.TaskID == charges[0].TaskID {
			resultKey = node.Metadata.StorageKey
		}
	}
	if !strings.HasPrefix(resultKey, "resource:") {
		t.Fatalf("result not bound: %s", resultKey)
	}
	var result model.Resource
	if err = db.Where("id = ? AND user_id = ?", strings.TrimPrefix(resultKey, "resource:"), group.ID).First(&result).Error; err != nil {
		t.Fatal(err)
	}
	data, err := os.ReadFile(filepath.Join(dir, "resources", filepath.FromSlash(result.ObjectKey)))
	if err != nil {
		t.Fatal(err)
	}
	decoded, err := png.Decode(bytes.NewReader(data))
	if err != nil {
		t.Fatal(err)
	}
	if decoded.Bounds().Dx() != 128 || decoded.Bounds().Dy() != 128 {
		t.Fatalf("result must be full source size: %v", decoded.Bounds())
	}
	if color.NRGBAModel.Convert(decoded.At(0, 0)) != color.NRGBAModel.Convert(source.At(0, 0)) {
		t.Fatal("outside original face changed")
	}
	if color.NRGBAModel.Convert(decoded.At(64, 64)) == color.NRGBAModel.Convert(source.At(64, 64)) {
		t.Fatal("face was not composited")
	}

	// A confirmed operation remains recoverable even if its canvas and source
	// disappear afterward; the original receipt must be returned without a new send.
	sourceDigest := sha256.Sum256(sourceBytes.Bytes())
	original := team.GenerationRequest{OperationID: charges[0].OperationID, CanvasID: charges[0].CanvasID, NodeID: charges[0].NodeID, CanvasRevision: charges[0].CanvasRevision, ConfigRevision: charges[0].ConfigRevision, RateRevision: charges[0].RateRevision, EmotionSourceSHA256: hex.EncodeToString(sourceDigest[:])}
	generator := team.NewGeneration(db, service, service.TaskService())
	changed := original
	changed.OperationID = "changed-source-confirmation"
	changed.EmotionSourceSHA256 = strings.Repeat("0", 64)
	if _, _, err := generator.Submit(token, changed); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("changed source confirmation accepted: %v", err)
	}
	var chargeCount int64
	if err = db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&chargeCount).Error; err != nil || chargeCount != 1 {
		t.Fatalf("changed source created a charge: %d %v", chargeCount, err)
	}
	if err = db.Model(&model.Resource{}).Where("id = ? AND user_id = ?", "source", group.ID).Update("status", model.ResourceStatusPending).Error; err != nil {
		t.Fatal(err)
	}
	deletedCanvas := db.Where("id = ? AND user_id = ?", "emotion-success", group.ID).Delete(&model.CanvasProject{})
	if deletedCanvas.Error != nil || deletedCanvas.RowsAffected != 1 {
		t.Fatalf("remove synthetic canvas: %v (%d rows)", deletedCanvas.Error, deletedCanvas.RowsAffected)
	}
	receipt, replayed, err := generator.Submit(token, original)
	if err != nil || !replayed || receipt.ID != charges[0].ID || receipt.TaskID != charges[0].TaskID {
		t.Fatalf("original emotion recovery: replay=%v charge=%q task=%q err=%v", replayed, receipt.ID, receipt.TaskID, err)
	}
	original.EmotionSourceSHA256 = strings.Repeat("0", 64)
	if _, _, err := generator.Submit(token, original); !errors.Is(err, team.ErrPointOperationConflict) {
		t.Fatalf("changed original operation accepted: %v", err)
	}
	select {
	case <-requests:
		t.Fatal("original recovery sent again")
	default:
	}
}

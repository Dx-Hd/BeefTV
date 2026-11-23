package handler

import (
	"archive/zip"
	"bytes"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

func canvasImportFixtureZIP(t *testing.T) ([]byte, []byte) {
	t.Helper()
	var pngData bytes.Buffer
	picture := image.NewRGBA(image.Rect(0, 0, 2, 2))
	picture.Set(0, 0, color.RGBA{R: 255, A: 255})
	if err := png.Encode(&pngData, picture); err != nil {
		t.Fatal(err)
	}
	imageBytes := pngData.Bytes()
	drawing := map[string]any{
		"version": 2, "engine": "excalidraw", "drawingId": "source-drawing", "revision": 7,
		"snapshot":  map[string]any{"elements": []any{map[string]any{"id": "shape", "type": "rectangle"}}, "files": map[string]any{}},
		"updatedAt": "2026-01-01T00:00:00Z", "shapeCount": 1, "pageCount": 1,
		"previewPath":      "projects/drawings/preview.png",
		"generationRender": map[string]any{"path": "projects/drawings/render.png", "pageId": "page", "width": 2, "height": 2, "mimeType": "image/png", "background": "white"},
	}
	file := map[string]any{"storageKey": "resource:old-media", "path": "projects/files/image.png", "mimeType": "image/png", "bytes": len(imageBytes)}
	manifest := map[string]any{"app": "infinite-canvas", "version": 4, "exportedAt": "2026-01-01T00:00:00Z", "projects": []any{map[string]any{
		"project": map[string]any{
			"id": "source-canvas", "revision": 8, "title": "导入画布", "nodes": []any{
				map[string]any{"id": "text", "type": "text", "title": "文本", "parentId": "group", "position": map[string]any{"x": 0, "y": 0}, "width": 100, "height": 100, "metadata": map[string]any{"content": "引用 @[asset:old-text]"}},
				map[string]any{"id": "image", "type": "image", "title": "图片", "position": map[string]any{"x": 10, "y": 10}, "width": 100, "height": 100, "metadata": map[string]any{"assetId": "old-image", "storageKey": "resource:old-media", "content": "/api/team/resources/old-media/file", "status": "success"}},
				map[string]any{"id": "drawing", "type": "drawing", "title": "绘图", "position": map[string]any{"x": 20, "y": 20}, "width": 100, "height": 100, "metadata": map[string]any{"drawingId": "source-drawing", "drawingEngine": "excalidraw", "drawingRevision": 7, "drawingShapeCount": 1, "drawingPageCount": 1}},
				map[string]any{"id": "group", "type": "frame", "title": "分组", "position": map[string]any{"x": -20, "y": -20}, "width": 300, "height": 200, "metadata": map[string]any{"frame": map[string]any{"collapsed": false, "expandedWidth": 300, "expandedHeight": 200}}},
			}, "connections": []any{}, "chatSessions": []any{}, "directorScenes": []any{}, "viewport": map[string]any{"x": 0, "y": 0, "k": 1},
		}, "files": []any{file}, "drawingDocuments": []any{drawing},
	}}}
	sidecar := map[string]any{"version": 1, "assets": []any{
		map[string]any{"document": map[string]any{"id": "old-text", "kind": "text", "title": "文字素材", "coverUrl": "", "tags": []any{}, "data": map[string]any{"content": "素材正文"}, "teamRevision": strings.Repeat("a", 64)}, "files": []any{}},
		map[string]any{"document": map[string]any{"id": "old-image", "kind": "image", "title": "图片素材", "coverUrl": "", "tags": []any{}, "data": map[string]any{"storageKey": "resource:old-media", "width": 2, "height": 2, "mimeType": "image/png", "bytes": len(imageBytes)}, "teamRevision": strings.Repeat("b", 64)}, "files": []any{map[string]any{"storageKey": "resource:old-media", "path": "team-assets/files/image.png", "mimeType": "image/png", "bytes": len(imageBytes)}}},
	}}
	encode := func(value any) []byte {
		data, err := json.Marshal(value)
		if err != nil {
			t.Fatal(err)
		}
		return data
	}
	entries := map[string][]byte{
		"projects.json": encode(manifest), "team-assets.json": encode(sidecar), "projects/files/image.png": imageBytes,
		"team-assets/files/image.png": imageBytes, "projects/drawings/preview.png": imageBytes, "projects/drawings/render.png": imageBytes,
		"projects/drawings/drawing.json": encode(drawing),
	}
	var result bytes.Buffer
	writer := zip.NewWriter(&result)
	keys := make([]string, 0, len(entries))
	for key := range entries {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	for _, key := range keys {
		entry, err := writer.Create(key)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := entry.Write(entries[key]); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return result.Bytes(), append([]byte(nil), imageBytes...)
}

func canvasImportMediaFixtureZIP(t *testing.T) []byte {
	t.Helper()
	original, _ := canvasImportFixtureZIP(t)
	reader, err := zip.NewReader(bytes.NewReader(original), int64(len(original)))
	if err != nil {
		t.Fatal(err)
	}
	entries := map[string][]byte{}
	for _, file := range reader.File {
		source, err := file.Open()
		if err != nil {
			t.Fatal(err)
		}
		entries[file.Name], err = io.ReadAll(source)
		_ = source.Close()
		if err != nil {
			t.Fatal(err)
		}
	}
	var manifest, sidecar map[string]any
	if err := json.Unmarshal(entries["projects.json"], &manifest); err != nil {
		t.Fatal(err)
	}
	if err := json.Unmarshal(entries["team-assets.json"], &sidecar); err != nil {
		t.Fatal(err)
	}
	var jpg bytes.Buffer
	if err := jpeg.Encode(&jpg, image.NewRGBA(image.Rect(0, 0, 2, 2)), nil); err != nil {
		t.Fatal(err)
	}
	webp, err := base64.StdEncoding.DecodeString("UklGRk4AAABXRUJQVlA4WAoAAAAAAAAAAQAAAQAAVlA4IDAAAADQAQCdASoCAAIAAUAmJaACdLoB+AADsAD+8ut//NgVzXPv9//S4P0uD9Lg/9KQAAA=")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := image.Decode(bytes.NewReader(webp)); err != nil {
		t.Fatalf("invalid synthetic WebP: %v", err)
	}
	var wav bytes.Buffer
	wav.WriteString("RIFF")
	_ = binary.Write(&wav, binary.LittleEndian, uint32(36+16000))
	wav.WriteString("WAVEfmt ")
	for _, value := range []any{uint32(16), uint16(1), uint16(1), uint32(8000), uint32(16000), uint16(2), uint16(16)} {
		_ = binary.Write(&wav, binary.LittleEndian, value)
	}
	wav.WriteString("data")
	_ = binary.Write(&wav, binary.LittleEndian, uint32(16000))
	wav.Write(make([]byte, 16000))
	mp3, err := os.ReadFile(filepath.Join("..", "app", "testdata", "managed-audio-fixture.mp3"))
	if err != nil {
		t.Fatal(err)
	}
	project := manifest["projects"].([]any)[0].(map[string]any)
	doc := project["project"].(map[string]any)
	for _, media := range []struct {
		name, kind, mime string
		data             []byte
	}{{"jpeg", "image", "image/jpeg", jpg.Bytes()}, {"webp", "image", "image/webp", webp}, {"wav", "audio", "audio/wav", wav.Bytes()}, {"mp3", "audio", "audio/mpeg", mp3}} {
		key := "resource:old-" + media.name
		url := "/api/team/resources/old-" + media.name + "/file"
		projectPath := "projects/files/" + media.name
		assetPath := "team-assets/files/" + media.name
		entries[projectPath], entries[assetPath] = media.data, media.data
		project["files"] = append(project["files"].([]any), map[string]any{"storageKey": key, "path": projectPath, "mimeType": media.mime, "bytes": len(media.data)})
		metadata := map[string]any{"content": url, "storageKey": key, "assetId": "old-asset-" + media.name, "mimeType": media.mime, "bytes": len(media.data), "status": "success"}
		data := map[string]any{"storageKey": key, "mimeType": media.mime, "bytes": len(media.data)}
		if media.kind == "image" {
			metadata["naturalWidth"], metadata["naturalHeight"] = 2, 2
			data["dataUrl"], data["width"], data["height"] = url, 2, 2
		} else {
			duration := 1000
			if media.name == "mp3" {
				duration = 150
			}
			metadata["durationMs"] = duration
			data["url"], data["durationMs"] = url, duration
		}
		doc["nodes"] = append(doc["nodes"].([]any), map[string]any{"id": media.name, "type": media.kind, "title": media.name, "position": map[string]any{"x": 0, "y": 0}, "width": 100, "height": 100, "metadata": metadata})
		assetDoc := map[string]any{"id": "old-asset-" + media.name, "kind": media.kind, "title": media.name, "coverUrl": "", "tags": []any{}, "data": data, "teamRevision": strings.Repeat("c", 64)}
		sidecar["assets"] = append(sidecar["assets"].([]any), map[string]any{"document": assetDoc, "files": []any{map[string]any{"storageKey": key, "path": assetPath, "mimeType": media.mime, "bytes": len(media.data)}}})
	}
	entries["projects.json"], err = json.Marshal(manifest)
	if err != nil {
		t.Fatal(err)
	}
	entries["team-assets.json"], err = json.Marshal(sidecar)
	if err != nil {
		t.Fatal(err)
	}
	var buffer bytes.Buffer
	writer := zip.NewWriter(&buffer)
	for name, data := range entries {
		file, err := writer.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := file.Write(data); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func TestTeamCanvasImportAtomicAndIdempotent(t *testing.T) {
	gin.SetMode(gin.TestMode)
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
	first, err := members.Create("owner", "first")
	if err != nil {
		t.Fatal(err)
	}
	second, err := members.Create("owner", "second")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) string {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(first.ID, "editor", team.RoleEditor)
	viewer := join(first.ID, "viewer", team.RoleViewer)
	otherEditor := join(first.ID, "editor-two", team.RoleEditor)
	outsider := join(second.ID, "outsider", team.RoleEditor)
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	router := gin.New()
	RegisterTeamCanvasImportRoutes(router.Group("/api/team"), workspace, func(c *gin.Context) string { return strings.TrimPrefix(c.GetHeader("Authorization"), "Bearer ") })
	call := func(method, operation, token string, body []byte) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(method, "/api/team/canvas-imports/"+operation, bytes.NewReader(body))
		req.Header.Set("Authorization", "Bearer "+token)
		record := httptest.NewRecorder()
		router.ServeHTTP(record, req)
		return record
	}
	archive, imageBytes := canvasImportFixtureZIP(t)
	if got := call(http.MethodPost, "viewer-op", viewer, archive); got.Code != http.StatusForbidden {
		t.Fatalf("viewer status=%d %s", got.Code, got.Body.String())
	}
	response := call(http.MethodPost, "import-op", editor, archive)
	if response.Code != http.StatusOK {
		t.Fatalf("import status=%d %s", response.Code, response.Body.String())
	}
	var envelope struct {
		Data team.CanvasImportResult `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil {
		t.Fatal(err)
	}
	result := envelope.Data
	if result.Status != "committed" || len(result.ProjectIDs) != 1 || len(result.AssetIDs) != 2 || len(result.ResourceIDs) != 3 {
		t.Fatalf("result=%+v", result)
	}
	if result.ProjectIDs[0] == "source-canvas" || result.AssetIDs[0] == "old-text" || result.ResourceIDs[0] == "old-media" {
		t.Fatalf("source identities reused: %+v", result)
	}
	canvasRaw, err := workspace.Canvas(editor, result.ProjectIDs[0])
	if err != nil {
		t.Fatal(err)
	}
	var imported struct {
		Nodes []struct {
			ID       string         `json:"id"`
			ParentID string         `json:"parentId"`
			Metadata map[string]any `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(canvasRaw, &imported); err != nil {
		t.Fatal(err)
	}
	if len(imported.Nodes) != 4 || imported.Nodes[0].ParentID != "group" || imported.Nodes[3].ID != "group" {
		t.Fatalf("nodes=%s", canvasRaw)
	}
	if got := imported.Nodes[0].Metadata["content"]; got != "引用 @[asset:"+result.AssetIDs[0]+"]" {
		t.Fatalf("mention=%v", got)
	}
	if got := imported.Nodes[1].Metadata["assetId"]; got != result.AssetIDs[1] {
		t.Fatalf("asset=%v", got)
	}
	if got := imported.Nodes[1].Metadata["storageKey"]; got != "resource:"+result.ResourceIDs[0] {
		t.Fatalf("storage=%v", got)
	}
	drawingID, _ := imported.Nodes[2].Metadata["drawingId"].(string)
	if drawingID == "" || drawingID == "source-drawing" {
		t.Fatalf("drawing id=%q", drawingID)
	}
	drawing, err := workspace.Drawing(editor, result.ProjectIDs[0], drawingID)
	if err != nil {
		t.Fatal(err)
	}
	if imported.Nodes[2].Metadata["drawingRevision"] != float64(drawing.Revision) || drawing.Revision == 7 || drawing.ShapeCount != 1 || drawing.Render == nil || drawing.PreviewResourceID == "" {
		t.Fatalf("drawing=%+v metadata=%v", drawing, imported.Nodes[2].Metadata)
	}
	for _, id := range result.ResourceIDs {
		stream, err := workspace.OpenMedia(editor, id, "")
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(stream.Body)
		_ = stream.Body.Close()
		if err != nil || !bytes.Equal(data, imageBytes) {
			t.Fatalf("resource bytes error=%v", err)
		}
	}
	replay := call(http.MethodPost, "import-op", editor, archive)
	if replay.Code != http.StatusOK || replay.Body.String() != response.Body.String() {
		t.Fatalf("replay %d %s", replay.Code, replay.Body.String())
	}
	conflict := call(http.MethodPost, "import-op", editor, append(append([]byte(nil), archive...), 0))
	if conflict.Code != http.StatusConflict {
		t.Fatalf("content conflict %d %s", conflict.Code, conflict.Body.String())
	}
	for _, token := range []string{otherEditor, outsider} {
		if got := call(http.MethodGet, "import-op", token, nil); got.Code == http.StatusOK {
			t.Fatalf("other member read import: %s", got.Body.String())
		}
	}
	if err := db.Callback().Create().Before("gorm:create").Register("fixture-import-failure", func(tx *gorm.DB) {
		if tx.Statement.Table == "canvas_drawings" {
			tx.AddError(io.ErrUnexpectedEOF)
		}
	}); err != nil {
		t.Fatal(err)
	}
	mediaArchive := canvasImportMediaFixtureZIP(t)
	failed := call(http.MethodPost, "failed-op", editor, mediaArchive)
	if err := db.Callback().Create().Remove("fixture-import-failure"); err != nil {
		t.Fatal(err)
	}
	if failed.Code == http.StatusOK {
		t.Fatalf("failed import reported success: %s", failed.Body.String())
	}
	var canvasCount, assetCount, resourceCount int64
	db.Model(&model.CanvasProject{}).Where("user_id = ?", first.ID).Count(&canvasCount)
	db.Model(&model.Asset{}).Where("user_id = ?", first.ID).Count(&assetCount)
	db.Model(&model.Resource{}).Where("user_id = ?", first.ID).Count(&resourceCount)
	if canvasCount != 1 || assetCount != 2 || resourceCount != 3 {
		t.Fatalf("partial rows canvas=%d assets=%d resources=%d", canvasCount, assetCount, resourceCount)
	}
	var resourceFiles int
	if err := filepath.WalkDir(filepath.Join(dir, "resources"), func(_ string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() {
			resourceFiles++
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if resourceFiles != 3 {
		t.Fatalf("orphan staged files=%d", resourceFiles)
	}
	retry := call(http.MethodPost, "failed-op", editor, mediaArchive)
	if retry.Code != http.StatusOK {
		t.Fatalf("retry %d %s", retry.Code, retry.Body.String())
	}
	var group sync.WaitGroup
	responses := make(chan *httptest.ResponseRecorder, 2)
	for range 2 {
		group.Add(1)
		go func() { defer group.Done(); responses <- call(http.MethodPost, "concurrent-op", editor, archive) }()
	}
	group.Wait()
	close(responses)
	canonical := call(http.MethodPost, "concurrent-op", editor, archive)
	if canonical.Code != http.StatusOK {
		t.Fatalf("concurrent retry %d %s", canonical.Code, canonical.Body.String())
	}
	for response := range responses {
		if response.Code == http.StatusOK && response.Body.String() != canonical.Body.String() {
			t.Fatalf("concurrent responses differ: %s %s", response.Body.String(), canonical.Body.String())
		}
	}
	db.Model(&model.CanvasProject{}).Where("user_id = ?", first.ID).Count(&canvasCount)
	db.Model(&model.Asset{}).Where("user_id = ?", first.ID).Count(&assetCount)
	db.Model(&model.Resource{}).Where("user_id = ?", first.ID).Count(&resourceCount)
	if canvasCount != 3 || assetCount != 10 || resourceCount != 13 {
		t.Fatalf("concurrent duplication canvas=%d assets=%d resources=%d", canvasCount, assetCount, resourceCount)
	}
	resourceFiles = 0
	if err := filepath.WalkDir(filepath.Join(dir, "resources"), func(_ string, entry os.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if !entry.IsDir() {
			resourceFiles++
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if resourceFiles != 13 {
		t.Fatalf("concurrent temporary files remain: %d", resourceFiles)
	}
}

package handler

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"image"
	"image/color"
	"image/png"
	"io"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

func personalMediaArchive(t *testing.T, duplicateAssetID bool) ([]byte, map[string][]byte) {
	t.Helper()
	var imageBytes bytes.Buffer
	if err := png.Encode(&imageBytes, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	wav := transcriptionTestWAV()
	assetID := "personal-audio"
	if duplicateAssetID {
		assetID = "personal-image"
	}
	media := map[string][]byte{"image:local": imageBytes.Bytes(), "audio:local": wav, "resource:personal-audio": wav}
	nodes := []any{
		map[string]any{"id": "frame", "type": "frame", "title": "组", "position": map[string]any{"x": -10, "y": -20}, "width": 400, "height": 400, "metadata": map[string]any{}},
		map[string]any{"id": "img", "type": "image", "title": "图片", "parentId": "frame", "position": map[string]any{"x": 25, "y": 30}, "width": 50, "height": 50, "metadata": map[string]any{"assetId": "personal-image", "storageKey": "image:local", "content": "blob:old-image", "mimeType": "image/png", "naturalWidth": 2, "naturalHeight": 2}},
		map[string]any{"id": "audio", "type": "audio", "title": "音频", "parentId": "frame", "position": map[string]any{"x": 80, "y": 30}, "width": 50, "height": 50, "metadata": map[string]any{"assetId": assetID, "storageKey": "audio:local", "content": "blob:old-audio", "mimeType": "audio/wav", "durationMs": 1000}},
		map[string]any{"id": "audio-resource", "type": "audio", "title": "资源音频", "position": map[string]any{"x": 120, "y": 30}, "width": 50, "height": 50, "metadata": map[string]any{"assetId": "personal-resource-audio", "storageKey": "resource:personal-audio", "content": "/api/resources/personal-audio/file", "mimeType": "audio/wav", "durationMs": 1000}},
	}
	files := []any{}
	for key, data := range media {
		mime := "audio/wav"
		if key == "image:local" {
			mime = "image/png"
		}
		files = append(files, map[string]any{"storageKey": key, "path": strings.ReplaceAll(key, ":", "-") + ".bin", "mimeType": mime, "bytes": len(data)})
	}
	manifest := map[string]any{"app": "infinite-canvas", "version": 4, "exportedAt": "fixture", "projects": []any{map[string]any{"project": map[string]any{"id": "personal", "title": "个人媒体", "nodes": nodes, "connections": []any{}}, "files": files}}}
	manifestBytes, err := json.Marshal(manifest)
	if err != nil {
		t.Fatal(err)
	}
	var out bytes.Buffer
	writer := zip.NewWriter(&out)
	for name, data := range media {
		entry, err := writer.Create(strings.ReplaceAll(name, ":", "-") + ".bin")
		if err != nil {
			t.Fatal(err)
		}
		if _, err := entry.Write(data); err != nil {
			t.Fatal(err)
		}
	}
	entry, err := writer.Create("projects.json")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := entry.Write(manifestBytes); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return out.Bytes(), media
}

func teamCoverArchive(t *testing.T) ([]byte, []byte) {
	t.Helper()
	mainImage := image.NewNRGBA(image.Rect(0, 0, 2, 2))
	coverImage := image.NewNRGBA(image.Rect(0, 0, 3, 3))
	coverImage.Set(1, 1, color.NRGBA{R: 255, A: 255})
	var mainBytes, coverBytes bytes.Buffer
	if err := png.Encode(&mainBytes, mainImage); err != nil {
		t.Fatal(err)
	}
	if err := png.Encode(&coverBytes, coverImage); err != nil {
		t.Fatal(err)
	}
	manifest, err := json.Marshal(map[string]any{"app": "infinite-canvas", "version": 4, "exportedAt": "fixture", "projects": []any{map[string]any{"project": map[string]any{"id": "source", "title": "fixture", "nodes": []any{map[string]any{"id": "image", "type": "image", "metadata": map[string]any{"assetId": "asset", "storageKey": "resource:main"}}}, "connections": []any{}}, "files": []any{}}}})
	if err != nil {
		t.Fatal(err)
	}
	sidecar, err := json.Marshal(map[string]any{"version": 1, "assets": []any{map[string]any{"document": map[string]any{"id": "asset", "kind": "image", "title": "fixture", "tags": []string{}, "teamRevision": strings.Repeat("a", 64), "coverUrl": "/api/team/resources/cover/file", "data": map[string]any{"storageKey": "resource:main", "dataUrl": "/api/team/resources/main/file", "width": 2, "height": 2, "bytes": mainBytes.Len(), "mimeType": "image/png"}}, "files": []any{map[string]any{"storageKey": "resource:main", "path": "main.png", "mimeType": "image/png", "bytes": mainBytes.Len()}, map[string]any{"storageKey": "resource:cover", "path": "cover.png", "mimeType": "image/png", "bytes": coverBytes.Len()}}}}})
	if err != nil {
		t.Fatal(err)
	}
	var archive bytes.Buffer
	writer := zip.NewWriter(&archive)
	for name, data := range map[string][]byte{"projects.json": manifest, "team-assets.json": sidecar, "main.png": mainBytes.Bytes(), "cover.png": coverBytes.Bytes()} {
		entry, err := writer.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := entry.Write(data); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return archive.Bytes(), coverBytes.Bytes()
}

func TestTeamCanvasImportPersonalMediaSQLite(t *testing.T) {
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
	group, err := members.Create("owner", "media")
	if err != nil {
		t.Fatal(err)
	}
	otherGroup, err := members.Create("owner", "other")
	if err != nil {
		t.Fatal(err)
	}
	_, otherInvitation, err := members.Invite(otherGroup.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, outsider, err := members.Join(otherInvitation, "outsider", "outsider", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	_, invitation, err := members.Invite(group.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invitation, "editor", "editor", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	invalid, _ := personalMediaArchive(t, true)
	if _, err := workspace.ImportCanvasArchive(token, "invalid-bindings", invalid); err == nil {
		t.Fatal("same asset ID accepted for different media")
	}
	archive, media := personalMediaArchive(t, false)
	if err := db.Callback().Create().Before("gorm:create").Register("fixture-personal-media-failure", func(tx *gorm.DB) {
		if tx.Statement.Table == "canvas_projects" {
			tx.AddError(io.ErrUnexpectedEOF)
		}
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.ImportCanvasArchive(token, "personal-media", archive); err == nil {
		t.Fatal("injected failure succeeded")
	}
	if err := db.Callback().Create().Remove("fixture-personal-media-failure"); err != nil {
		t.Fatal(err)
	}
	var count int64
	for _, table := range []any{&model.CanvasProject{}, &model.Asset{}, &model.Resource{}} {
		if err := db.Model(table).Where("user_id = ?", group.ID).Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("rollback left %T rows: %d %v", table, count, err)
		}
	}
	result, err := workspace.ImportCanvasArchive(token, "personal-media", archive)
	if err != nil {
		t.Fatal(err)
	}
	if len(result.ProjectIDs) != 1 || len(result.AssetIDs) != 3 || len(result.ResourceIDs) != 3 {
		t.Fatalf("unexpected import receipt: %+v", result)
	}
	replay, err := workspace.ImportCanvasArchive(token, "personal-media", archive)
	if err != nil || replay.ProjectIDs[0] != result.ProjectIDs[0] || replay.AssetIDs[0] != result.AssetIDs[0] {
		t.Fatalf("original import not recovered: %+v %v", replay, err)
	}
	raw, err := workspace.Canvas(token, result.ProjectIDs[0])
	if err != nil {
		t.Fatal(err)
	}
	var document struct {
		Nodes []struct {
			ID       string             `json:"id"`
			Parent   string             `json:"parentId"`
			Position map[string]float64 `json:"position"`
			Metadata map[string]any     `json:"metadata"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(raw, &document); err != nil {
		t.Fatal(err)
	}
	sources := map[string]string{"img": "image:local", "audio": "audio:local", "audio-resource": "resource:personal-audio"}
	for _, node := range document.Nodes {
		source, ok := sources[node.ID]
		if !ok {
			continue
		}
		key, _ := node.Metadata["storageKey"].(string)
		if !strings.HasPrefix(key, "resource:") || len(key) <= len("resource:") || node.Metadata["assetId"] == "" || node.Metadata["content"] != "/api/team/resources/"+key[len("resource:"):]+"/file" {
			t.Fatalf("node %s missing team binding: %+v", node.ID, node.Metadata)
		}
		if node.ID == "img" && (node.Parent != "frame" || node.Position["x"] != 25 || node.Position["y"] != 30) {
			t.Fatalf("group or absolute position changed: %+v", node)
		}
		stream, err := workspace.OpenMedia(token, key[len("resource:"):], "")
		if err != nil {
			t.Fatal(err)
		}
		actual, readErr := io.ReadAll(stream.Body)
		_ = stream.Body.Close()
		if readErr != nil || !bytes.Equal(actual, media[source]) {
			t.Fatalf("media %s changed", node.ID)
		}
		if foreign, err := workspace.OpenMedia(outsider, key[len("resource:"):], ""); err == nil {
			_ = foreign.Body.Close()
			t.Fatalf("other team read %s", node.ID)
		}
	}
	t.Run("independent cover survives import and replay", func(t *testing.T) {
		coverArchive, expected := teamCoverArchive(t)
		receipt, err := workspace.ImportCanvasArchive(token, "team-cover", coverArchive)
		if err != nil || len(receipt.AssetIDs) != 1 || len(receipt.ResourceIDs) != 2 {
			t.Fatalf("cover import failed: %+v %v", receipt, err)
		}
		again, err := workspace.ImportCanvasArchive(token, "team-cover", coverArchive)
		if err != nil || len(again.AssetIDs) != 1 || again.AssetIDs[0] != receipt.AssetIDs[0] {
			t.Fatalf("cover import replay failed: %+v %v", again, err)
		}
		raw, err := workspace.Asset(token, receipt.AssetIDs[0])
		if err != nil {
			t.Fatal(err)
		}
		var imported struct {
			CoverURL string `json:"coverUrl"`
		}
		if err := json.Unmarshal(raw, &imported); err != nil {
			t.Fatal(err)
		}
		coverID := strings.TrimSuffix(strings.TrimPrefix(imported.CoverURL, "/api/team/resources/"), "/file")
		if coverID == imported.CoverURL || coverID == "" || coverID == "cover" {
			t.Fatalf("cover reference not rebound: %q", imported.CoverURL)
		}
		stream, err := workspace.OpenMedia(token, coverID, "")
		if err != nil {
			t.Fatal(err)
		}
		actual, readErr := io.ReadAll(stream.Body)
		_ = stream.Body.Close()
		if readErr != nil || !bytes.Equal(actual, expected) {
			t.Fatal("imported cover content changed")
		}
		if foreign, err := workspace.OpenMedia(outsider, coverID, ""); err == nil {
			_ = foreign.Body.Close()
			t.Fatal("another team read the imported cover")
		}
	})
}

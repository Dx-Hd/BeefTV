package handler

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"io"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"gorm.io/gorm"
)

func nestedGroupImportFixture(t *testing.T, crossCanvas bool) []byte {
	t.Helper()
	original, _ := canvasImportFixtureZIP(t)
	reader, err := zip.NewReader(bytes.NewReader(original), int64(len(original)))
	if err != nil {
		t.Fatal(err)
	}
	entries := map[string][]byte{}
	for _, file := range reader.File {
		input, err := file.Open()
		if err != nil {
			t.Fatal(err)
		}
		entries[file.Name], err = io.ReadAll(input)
		_ = input.Close()
		if err != nil {
			t.Fatal(err)
		}
	}
	var manifest map[string]any
	if err := json.Unmarshal(entries["projects.json"], &manifest); err != nil {
		t.Fatal(err)
	}
	projects := manifest["projects"].([]any)
	first := projects[0].(map[string]any)["project"].(map[string]any)
	nodes := first["nodes"].([]any)
	nodes[3].(map[string]any)["parentId"] = "outer"
	first["nodes"] = append(nodes, map[string]any{"id": "outer", "type": "frame", "title": "外层", "position": map[string]any{"x": -100, "y": -80}, "width": 600, "height": 500, "metadata": map[string]any{"frame": map[string]any{"collapsed": false, "expandedWidth": 600, "expandedHeight": 500}}})
	if crossCanvas {
		projects = append(projects, map[string]any{"project": map[string]any{"id": "other-canvas", "title": "invalid", "nodes": []any{map[string]any{"id": "other-node", "type": "text", "parentId": "outer", "metadata": map[string]any{"content": "invalid"}}}, "connections": []any{}}, "files": []any{}})
		manifest["projects"] = projects
	}
	entries["projects.json"], err = json.Marshal(manifest)
	if err != nil {
		t.Fatal(err)
	}
	var buffer bytes.Buffer
	writer := zip.NewWriter(&buffer)
	for name, data := range entries {
		output, err := writer.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := output.Write(data); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func nestedPersonalGroupImportFixture(t *testing.T) []byte {
	t.Helper()
	project := map[string]any{"id": "personal-canvas", "title": "嵌套分组", "nodes": []any{
		map[string]any{"id": "outer", "type": "frame", "title": "外层", "position": map[string]any{"x": -100, "y": -80}, "width": 600, "height": 500, "metadata": map[string]any{}},
		map[string]any{"id": "group", "type": "frame", "title": "内层", "parentId": "outer", "position": map[string]any{"x": -20, "y": -20}, "width": 300, "height": 200, "metadata": map[string]any{}},
		map[string]any{"id": "text", "type": "text", "title": "文本", "parentId": "group", "position": map[string]any{"x": 0, "y": 0}, "width": 100, "height": 100, "metadata": map[string]any{"content": "个人归档"}},
	}, "connections": []any{}, "viewport": map[string]any{"x": 0, "y": 0, "k": 1}}
	manifest := map[string]any{"app": "infinite-canvas", "version": 4, "exportedAt": "fixture", "projects": []any{map[string]any{"project": project, "files": []any{}}}}
	data, err := json.Marshal(manifest)
	if err != nil {
		t.Fatal(err)
	}
	var buffer bytes.Buffer
	writer := zip.NewWriter(&buffer)
	entry, err := writer.Create("projects.json")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := entry.Write(data); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func TestTeamCanvasImportNestedGroupsSQLite(t *testing.T) {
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
	group, err := members.Create("owner", "groups")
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
	if _, err := workspace.ImportCanvasArchive(token, "cross-canvas", nestedGroupImportFixture(t, true)); err == nil {
		t.Fatal("cross-canvas parent accepted")
	}
	valid := nestedGroupImportFixture(t, false)
	if err := db.Callback().Create().Before("gorm:create").Register("fixture-groups-failure", func(tx *gorm.DB) {
		if tx.Statement.Table == "canvas_drawings" {
			tx.AddError(io.ErrUnexpectedEOF)
		}
	}); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.ImportCanvasArchive(token, "groups-op", valid); err == nil {
		t.Fatal("injected error reported success")
	}
	if err := db.Callback().Create().Remove("fixture-groups-failure"); err != nil {
		t.Fatal(err)
	}
	var canvases, assets, resources int64
	db.Model(&model.CanvasProject{}).Where("user_id = ?", group.ID).Count(&canvases)
	db.Model(&model.Asset{}).Where("user_id = ?", group.ID).Count(&assets)
	db.Model(&model.Resource{}).Where("user_id = ?", group.ID).Count(&resources)
	if canvases != 0 || assets != 0 || resources != 0 {
		t.Fatalf("partial import %d %d %d", canvases, assets, resources)
	}
	result, err := workspace.ImportCanvasArchive(token, "groups-op", valid)
	if err != nil {
		t.Fatal(err)
	}
	replay, err := workspace.ImportCanvasArchive(token, "groups-op", valid)
	if err != nil || len(result.ProjectIDs) != 1 || len(replay.ProjectIDs) != 1 || replay.ProjectIDs[0] != result.ProjectIDs[0] {
		t.Fatalf("retry=%+v replay=%+v err=%v", result, replay, err)
	}
	document, err := workspace.Canvas(token, result.ProjectIDs[0])
	if err != nil {
		t.Fatal(err)
	}
	var canvas struct {
		Nodes []struct {
			ID       string                 `json:"id"`
			ParentID string                 `json:"parentId"`
			Position struct{ X, Y float64 } `json:"position"`
		} `json:"nodes"`
	}
	if err := json.Unmarshal(document, &canvas); err != nil {
		t.Fatal(err)
	}
	if len(canvas.Nodes) != 5 || canvas.Nodes[0].ParentID != "group" || canvas.Nodes[3].ParentID != "outer" || canvas.Nodes[4].Position.X != -100 || canvas.Nodes[4].Position.Y != -80 {
		t.Fatalf("nested groups not preserved: %s", document)
	}
}

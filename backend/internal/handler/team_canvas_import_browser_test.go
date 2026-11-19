package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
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

func TestTeamCanvasImportBrowser(t *testing.T) {
	bundlePath := os.Getenv("TEAM_CANVAS_IMPORT_BROWSER_BUNDLE")
	if bundlePath == "" {
		t.Skip("isolated browser bundle not configured")
	}
	bundle, err := os.ReadFile(bundlePath)
	if err != nil {
		t.Fatal(err)
	}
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
		member, token, err := members.Join(invitation, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	editor, editorToken := join("editor", team.RoleEditor)
	viewer, viewerToken := join("viewer", team.RoleViewer)
	service := app.NewLocal(repository.New(db), dir)
	t.Cleanup(func() { _ = service.Close() })
	workspace := team.NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
	archive := canvasImportMediaFixtureZIP(t)
	source, err := workspace.ImportCanvasArchive(editorToken, "seed", archive)
	if err != nil {
		t.Fatal(err)
	}
	sourceDocument, err := workspace.Canvas(editorToken, source.ProjectIDs[0])
	if err != nil {
		t.Fatal(err)
	}
	router := gin.New()
	router.GET("/fixture.zip", func(c *gin.Context) { c.Data(http.StatusOK, "application/zip", archive) })
	router.GET("/app.js", func(c *gin.Context) { c.Data(http.StatusOK, "text/javascript; charset=utf-8", bundle) })
	router.GET("/fixture", func(c *gin.Context) {
		member, session := editor, editorToken
		if c.Query("role") == "viewer" {
			member, session = viewer, viewerToken
		}
		fixture, _ := json.Marshal(map[string]any{"token": session, "teamId": member.TeamID, "memberId": member.ID, "role": member.Role, "project": sourceDocument})
		body := fmt.Sprintf(`<!doctype html><button id="export">导出</button><button id="import">导入</button><button id="check">核对原操作</button><output id="status"></output><script>window.importFixture=%s</script><script type="module" src="/app.js"></script>`, fixture)
		c.Data(http.StatusOK, "text/html; charset=utf-8", []byte(body))
	})
	mux := http.NewServeMux()
	mux.Handle("/api/team/", TeamMemberHandler(members, points.New(db), workspace, nil, nil, "owner"))
	mux.Handle("/", router)
	server := httptest.NewServer(mux)
	defer server.Close()
	_, sourceFile, _, _ := runtime.Caller(0)
	driver, err := filepath.Abs(filepath.Join(filepath.Dir(sourceFile), "../../../web/test/fixtures/team-canvas-import-browser-driver.mjs"))
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	command := exec.CommandContext(ctx, "node", driver, server.URL)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("isolated browser failed: %v\n%s", err, output)
	}
	if !strings.Contains(string(output), "team import browser fixture passed") {
		t.Fatalf("unexpected browser result: %s", output)
	}
	var canvases, assets, resources int64
	db.Model(&model.CanvasProject{}).Where("user_id = ?", group.ID).Count(&canvases)
	db.Model(&model.Asset{}).Where("user_id = ?", group.ID).Count(&assets)
	db.Model(&model.Resource{}).Where("user_id = ?", group.ID).Count(&resources)
	if canvases != 2 || assets != 12 || resources != 14 {
		t.Fatalf("duplicate or missing results: canvases=%d assets=%d resources=%d", canvases, assets, resources)
	}
	after, err := workspace.Canvas(editorToken, source.ProjectIDs[0])
	if err != nil || !bytes.Equal(sourceDocument, after) {
		t.Fatalf("source canvas changed: err=%v before=%s after=%s", err, sourceDocument, after)
	}
}

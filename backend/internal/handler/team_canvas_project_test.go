package handler

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamCanvasLinkedProjectRoutes(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "project.db")})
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
	if err := db.Create(&model.Workspace{ID: "project-owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("project-owner", "团队一")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := members.Create("project-owner", "团队二")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "project-owner"}
	join := func(teamID, login, role string) string {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join(group.ID, "project-editor", team.RoleEditor)
	admin := join(group.ID, "project-admin", team.RoleAdmin)
	viewer := join(group.ID, "project-viewer", team.RoleViewer)
	outsider := join(foreign.ID, "project-outsider", team.RoleEditor)
	projects := project.New(repository.New(db), project.Dependencies{})
	item, err := projects.CreateProject(group.ID, project.CreateProjectRequest{Name: "关联项目"})
	if err != nil {
		t.Fatal(err)
	}
	unit, err := projects.CreateProjectUnit(group.ID, item.ID, project.CreateProjectUnitRequest{Title: "测试章节", SourceText: "章节正文"})
	if err != nil {
		t.Fatal(err)
	}
	workspace := team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"project-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", item.ID, 1); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(members, nil, workspace, nil, nil, "project-owner")
	base := "/api/team/projects/" + item.ID
	call := func(method, path, token string, body []byte) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(method, path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	require := func(response *httptest.ResponseRecorder, status int) {
		t.Helper()
		if response.Code != status {
			t.Fatalf("status %d, want %d: %s", response.Code, status, response.Body.String())
		}
	}
	detailPath := base + "/canvas-detail?canvasId=project-canvas"
	require(call(http.MethodGet, detailPath, "", nil), http.StatusUnauthorized)
	require(call(http.MethodGet, detailPath, outsider, nil), http.StatusNotFound)
	detail := call(http.MethodGet, detailPath, viewer, nil)
	require(detail, http.StatusOK)
	if strings.Contains(detail.Body.String(), "章节正文") || strings.Contains(detail.Body.String(), `"tasks"`) || strings.Contains(detail.Body.String(), "defaultImageModel") {
		t.Fatalf("detail exposed unrelated fields: %s", detail.Body.String())
	}
	var envelope struct {
		Data team.CanvasLinkedProjectDetail `json:"data"`
	}
	if err := json.Unmarshal(detail.Body.Bytes(), &envelope); err != nil || len(envelope.Data.Units) != 1 {
		t.Fatalf("invalid detail: %s %v", detail.Body.String(), err)
	}
	chapterPath := base + "/units/" + unit.ID + "?canvasId=project-canvas"
	chapter := call(http.MethodGet, chapterPath, viewer, nil)
	require(chapter, http.StatusOK)
	if !strings.Contains(chapter.Body.String(), "章节正文") {
		t.Fatalf("chapter body missing: %s", chapter.Body.String())
	}
	require(call(http.MethodGet, chapterPath, outsider, nil), http.StatusNotFound)
	style, _ := json.Marshal(map[string]any{"canvasId": "project-canvas", "revision": envelope.Data.Project.Revision, "stylePresetId": "fixture", "styleProfileJson": ""})
	require(call(http.MethodPatch, base+"/canvas-style", viewer, style), http.StatusForbidden)
	require(call(http.MethodPatch, base+"/canvas-style", outsider, style), http.StatusNotFound)
	require(call(http.MethodPatch, base+"/canvas-style", editor, style), http.StatusOK)
	require(call(http.MethodPatch, base+"/canvas-style", editor, style), http.StatusConflict)
	adminStyle, _ := json.Marshal(map[string]any{"canvasId": "project-canvas", "revision": envelope.Data.Project.Revision + 1, "stylePresetId": "admin-fixture", "styleProfileJson": ""})
	require(call(http.MethodPatch, base+"/canvas-style", admin, adminStyle), http.StatusOK)
}

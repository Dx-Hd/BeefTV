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
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamCanvasDrawingRoutes(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "drawing.db")})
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
	if err := db.Create(&model.Workspace{ID: "drawing-owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("drawing-owner", "团队一")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := members.Create("drawing-owner", "团队二")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "drawing-owner"}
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
	editor := join(group.ID, "drawing-editor", team.RoleEditor)
	second := join(group.ID, "drawing-second", team.RoleEditor)
	viewer := join(group.ID, "drawing-viewer", team.RoleViewer)
	admin := join(group.ID, "drawing-admin", team.RoleAdmin)
	outsider := join(foreign.ID, "drawing-outsider", team.RoleEditor)
	workspace := team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	for _, item := range []struct{ token, id string }{{editor, "drawing-canvas"}, {editor, "other-canvas"}, {outsider, "foreign-canvas"}} {
		document, _ := json.Marshal(map[string]any{"id": item.id, "revision": 0, "title": item.id, "nodes": []any{map[string]any{"id": "node", "type": "drawing", "metadata": map[string]any{"drawingId": "sketch"}}}, "connections": []any{}})
		if _, err := workspace.CreateCanvas(item.token, document); err != nil {
			t.Fatal(err)
		}
	}
	for _, resource := range []model.Resource{
		{ID: "drawing-preview", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady},
		{ID: "drawing-render", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady},
		{ID: "foreign-preview", UserID: foreign.ID, Kind: "image", Status: model.ResourceStatusReady},
	} {
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	router := TeamMemberHandler(members, nil, workspace, nil, nil, "drawing-owner")
	path := "/api/team/canvases/drawing-canvas/drawings/sketch"
	call := func(method, target, token string, payload any) *httptest.ResponseRecorder {
		t.Helper()
		body, _ := json.Marshal(payload)
		req := httptest.NewRequest(method, target, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		result := httptest.NewRecorder()
		router.ServeHTTP(result, req)
		return result
	}
	payload := func(revision int, content, preview, renderKey string) map[string]any {
		return map[string]any{"drawing": map[string]any{
			"drawingId": "sketch", "engine": "excalidraw", "revision": revision,
			"snapshot": map[string]any{"elements": []any{map[string]any{"id": content}}}, "shapeCount": 1, "pageCount": 1,
			"previewResourceId": preview, "render": map[string]any{"resourceId": "drawing-render", "storageKey": renderKey, "background": "white"},
		}}
	}
	require := func(result *httptest.ResponseRecorder, status int) {
		t.Helper()
		if result.Code != status {
			t.Fatalf("status %d, want %d: %s", result.Code, status, result.Body.String())
		}
	}
	read := func(result *httptest.ResponseRecorder) canvas.CanvasDrawingDocument {
		t.Helper()
		var response struct {
			Data struct {
				Drawing canvas.CanvasDrawingDocument `json:"drawing"`
			} `json:"data"`
		}
		if err := json.Unmarshal(result.Body.Bytes(), &response); err != nil {
			t.Fatal(err)
		}
		return response.Data.Drawing
	}

	require(call(http.MethodGet, path, "", nil), http.StatusUnauthorized)
	initial := payload(0, "initial", "drawing-preview", "resource:drawing-render")
	created := call(http.MethodPut, path, editor, initial)
	require(created, http.StatusOK)
	if drawing := read(created); drawing.Revision != 1 || drawing.PreviewResourceID != "drawing-preview" || drawing.Render == nil || drawing.Render.ResourceID != "drawing-render" {
		t.Fatalf("created drawing: %+v", drawing)
	}
	for _, token := range []string{second, viewer, admin} {
		loaded := call(http.MethodGet, path, token, nil)
		require(loaded, http.StatusOK)
		if drawing := read(loaded); drawing.Revision != 1 || !strings.Contains(string(drawing.Snapshot), "initial") {
			t.Fatalf("second member did not read drawing: %+v", drawing)
		}
		if strings.Contains(loaded.Body.String(), token) {
			t.Fatal("session appeared in drawing response")
		}
	}
	require(call(http.MethodPut, path, viewer, payload(1, "viewer", "drawing-preview", "resource:drawing-render")), http.StatusForbidden)
	require(call(http.MethodDelete, path, viewer, nil), http.StatusForbidden)
	require(call(http.MethodGet, path, outsider, nil), http.StatusNotFound)
	require(call(http.MethodPut, path, outsider, initial), http.StatusNotFound)
	otherPath := "/api/team/canvases/other-canvas/drawings/sketch"
	require(call(http.MethodGet, otherPath, editor, nil), http.StatusNotFound)
	require(call(http.MethodPut, otherPath, editor, initial), http.StatusConflict)
	require(call(http.MethodPut, path, editor, payload(1, "foreign", "foreign-preview", "resource:drawing-render")), http.StatusBadRequest)
	require(call(http.MethodPut, path, editor, payload(1, "mismatch", "drawing-preview", "resource:foreign-preview")), http.StatusBadRequest)
	updated := payload(1, "second-member", "drawing-preview", "resource:drawing-render")
	result := call(http.MethodPut, path, second, updated)
	require(result, http.StatusOK)
	if read(result).Revision != 2 {
		t.Fatal("second member did not advance drawing revision")
	}
	require(call(http.MethodPut, path, second, updated), http.StatusOK)
	require(call(http.MethodPut, path, editor, payload(1, "stale-draft", "drawing-preview", "resource:drawing-render")), http.StatusConflict)
	adminUpdate := call(http.MethodPut, path, admin, payload(2, "admin-update", "drawing-preview", "resource:drawing-render"))
	require(adminUpdate, http.StatusOK)
	if read(adminUpdate).Revision != 3 {
		t.Fatal("admin did not advance drawing revision")
	}
	require(call(http.MethodDelete, "/api/team/canvases/drawing-canvas?revision=1", admin, nil), http.StatusConflict)
	if _, _, err := workspace.CommitCanvas(second, "drawing-canvas", 1, json.RawMessage(`{"nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	require(call(http.MethodDelete, path, editor, nil), http.StatusConflict)
	require(call(http.MethodDelete, path, admin, nil), http.StatusConflict)
	require(call(http.MethodDelete, "/api/team/canvases/drawing-canvas?revision=2", admin, nil), http.StatusConflict)
	orphanUpdate := call(http.MethodPut, path, editor, payload(3, "edit-after-node-delete", "drawing-preview", "resource:drawing-render"))
	require(orphanUpdate, http.StatusOK)
	retained := call(http.MethodGet, path, viewer, nil)
	require(retained, http.StatusOK)
	if drawing := read(retained); drawing.Revision != 4 || !strings.Contains(string(drawing.Snapshot), "edit-after-node-delete") {
		t.Fatalf("drawing changed after stale save or node deletion: %+v", drawing)
	}
	member, err := members.Authenticate(second)
	if err != nil {
		t.Fatal(err)
	}
	if err := members.UpdateMember(group.ID, member.ID, owner, team.RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	require(call(http.MethodGet, path, second, nil), http.StatusUnauthorized)
}

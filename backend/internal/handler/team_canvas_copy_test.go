package handler

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamCanvasDrawingCopyRoutes(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "copy.db")})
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
	if err := db.Create(&model.Workspace{ID: "copy-owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("copy-owner", "团队一")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := members.Create("copy-owner", "团队二")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "copy-owner"}
	join := func(teamID, login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	member, editor := join(group.ID, "copy-editor", team.RoleEditor)
	_, viewer := join(group.ID, "copy-viewer", team.RoleViewer)
	_, outsider := join(foreign.ID, "copy-outsider", team.RoleEditor)
	workspace := team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"source","revision":0,"title":"源画布","nodes":[{"id":"node","type":"drawing","metadata":{"drawingId":"sketch","drawingRevision":1,"drawingShapeCount":1,"drawingPageCount":1}}],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.SaveDrawing(editor, "source", "sketch", json.RawMessage(`{"drawingId":"sketch","engine":"excalidraw","revision":0,"snapshot":{"elements":[{"id":"shape"}]},"shapeCount":1,"pageCount":1}`)); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(members, nil, workspace, nil, nil, "copy-owner")
	path := "/api/team/canvas-copies/copy-operation"
	raw := []byte(`{"sourceCanvasId":"source","sourceRevision":1,"drawings":[{"drawingId":"sketch","revision":1}]}`)
	call := func(method, token string, body []byte) *httptest.ResponseRecorder {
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
	require(call(http.MethodPost, "", raw), http.StatusUnauthorized)
	require(call(http.MethodPost, viewer, raw), http.StatusForbidden)
	require(call(http.MethodPost, outsider, raw), http.StatusNotFound)
	created := call(http.MethodPost, editor, raw)
	require(created, http.StatusOK)
	var response struct {
		Data team.CanvasCopyResult `json:"data"`
	}
	if err := json.Unmarshal(created.Body.Bytes(), &response); err != nil || response.Data.CanvasID == "" || len(response.Data.Drawings) != 1 {
		t.Fatalf("invalid receipt: %s %v", created.Body.String(), err)
	}
	status := call(http.MethodGet, editor, nil)
	require(status, http.StatusOK)
	if !bytes.Contains(status.Body.Bytes(), []byte(response.Data.CanvasID)) {
		t.Fatalf("status lost target: %s", status.Body.String())
	}
	replay := call(http.MethodPost, editor, raw)
	require(replay, http.StatusOK)
	if !bytes.Equal(created.Body.Bytes(), replay.Body.Bytes()) {
		t.Fatalf("replay changed result: %s", replay.Body.String())
	}
	require(call(http.MethodPost, editor, append(append([]byte{}, raw...), ' ')), http.StatusConflict)
	if _, _, err := workspace.CommitCanvas(editor, "source", 1, json.RawMessage(`{"title":"已更新"}`)); err != nil {
		t.Fatal(err)
	}
	path = "/api/team/canvas-copies/stale-operation"
	stale := call(http.MethodPost, editor, raw)
	require(stale, http.StatusConflict)
	if !bytes.Contains(stale.Body.Bytes(), []byte(`"reason":"team_canvas_copy_source_changed"`)) {
		t.Fatalf("stale source missing rejection reason: %s", stale.Body.String())
	}
	path = "/api/team/canvas-copies/copy-operation"
	require(call(http.MethodPost, editor, raw), http.StatusOK)
	require(call(http.MethodGet, outsider, nil), http.StatusNotFound)
	require(call(http.MethodGet, viewer, nil), http.StatusForbidden)
	active := false
	if err := members.UpdateMember(group.ID, member.ID, owner, team.RoleEditor, &active); err != nil {
		t.Fatal(err)
	}
	require(call(http.MethodGet, editor, nil), http.StatusUnauthorized)
}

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
	"infinite-canvas/backend/internal/editing"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func teamBool(value bool) *bool { return &value }

func TestTeamMemberEntryHasIsolatedRoutesAndNoCosts(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	service := team.New(db)
	workspace, err := service.Create("owner", "team")
	if err != nil {
		t.Fatal(err)
	}
	_, invite, err := service.Invite(workspace.ID, team.Principal{WorkspaceID: "owner"}, team.RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	pricing := points.New(db)
	if _, err := pricing.Save(0, []points.Rate{{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	router := TeamMemberHandler(service, pricing, team.NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil), nil, nil, "owner")
	call := func(method, path string, payload any, token string) *httptest.ResponseRecorder {
		body, _ := json.Marshal(payload)
		req := httptest.NewRequest(method, "http://localhost"+path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		result := httptest.NewRecorder()
		router.ServeHTTP(result, req)
		return result
	}
	for _, path := range []string{"/api/workspace/model-config", "/api/settings/point-rates", "/api/teams"} {
		if result := call("GET", path, nil, ""); result.Code != http.StatusNotFound {
			t.Fatalf("owner route exposed %s: %d", path, result.Code)
		}
	}
	if result := call("GET", "/api/team/me", nil, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous member: %d", result.Code)
	}
	if result := call("GET", "/api/team/canvas-imports/import-op", nil, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous import status: %d", result.Code)
	}
	if result := call("POST", "/api/team/timeline/render-plan", nil, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous timeline plan: %d", result.Code)
	}
	if result := call("GET", "/api/team/projects/fixture/canvas-detail?canvasId=fixture", nil, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous canvas project: %d", result.Code)
	}
	joined := call("POST", "/api/team/join", map[string]string{"invitation": invite, "login": "member", "displayName": "成员", "password": "a-secure-passphrase"}, "")
	if joined.Code != http.StatusOK {
		t.Fatalf("join: %d %s", joined.Code, joined.Body.String())
	}
	var body struct {
		Data struct {
			Session string           `json:"session"`
			Member  model.TeamMember `json:"member"`
		} `json:"data"`
	}
	if err := json.Unmarshal(joined.Body.Bytes(), &body); err != nil || body.Data.Session == "" {
		t.Fatalf("join response: %v", err)
	}
	if strings.Contains(joined.Body.String(), "passwordHash") || strings.Contains(joined.Body.String(), "a-secure-passphrase") {
		t.Fatal("password leaked")
	}
	if result := call("GET", "/api/team/me", nil, body.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("member session: %d", result.Code)
	}
	if result := call("GET", "/api/team/canvas-imports/import-op", nil, body.Data.Session); result.Code != http.StatusNotFound {
		t.Fatalf("missing import receipt: %d", result.Code)
	}
	if result := call("POST", "/api/team/canvas-imports/import-op", nil, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer imported canvas: %d", result.Code)
	}
	_, editorInvite, err := service.Invite(workspace.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, editorToken, err := service.Join(editorInvite, "editor", "编辑成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	created := call("POST", "/api/team/canvases", map[string]any{"document": map[string]any{"id": "canvas-1", "revision": 0, "title": "团队画布", "nodes": []any{}, "connections": []any{}}}, editorToken)
	if created.Code != http.StatusOK {
		t.Fatalf("create canvas: %d %s", created.Code, created.Body.String())
	}
	if result := call("GET", "/api/team/canvases/canvas-1", nil, body.Data.Session); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "团队画布") {
		t.Fatalf("viewer canvas: %d %s", result.Code, result.Body.String())
	}
	if result := call("PUT", "/api/team/canvases/canvas-1", map[string]any{"revision": 1, "document": map[string]string{"title": "越权修改"}}, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer wrote canvas: %d", result.Code)
	}
	if result := call("PUT", "/api/team/canvases/canvas-1", map[string]any{"revision": 1, "document": map[string]string{"title": "编辑完成"}}, editorToken); result.Code != http.StatusOK {
		t.Fatalf("editor canvas: %d %s", result.Code, result.Body.String())
	}
	if result := call("PUT", "/api/team/canvases/canvas-1", map[string]any{"revision": 1, "document": map[string]string{"title": "旧版本"}}, editorToken); result.Code != http.StatusConflict {
		t.Fatalf("stale canvas: %d %s", result.Code, result.Body.String())
	}
	_, adminInvite, err := service.Invite(workspace.ID, team.Principal{WorkspaceID: "owner"}, team.RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, adminToken, err := service.Join(adminInvite, "admin", "管理员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	planRequest := task.TimelineRenderPlanRequest{
		Timeline: editing.Project{Version: 2, DurationMs: 2000, Tracks: []editing.Track{{ID: "v"}}, Clips: []editing.Clip{{ID: "clip", Kind: "video", NodeID: "node", TrackID: "v", DurationMs: 2000, Volume: 1, DirectMedia: &editing.DirectMedia{StorageKey: "resource:fixture"}}}},
		Sources:  []editing.SourceMeta{{ID: "node", DurationMs: 4000}},
	}
	for role, session := range map[string]string{"viewer": body.Data.Session, "editor": editorToken, "admin": adminToken} {
		if result := call("POST", "/api/team/timeline/render-plan", planRequest, session); result.Code != http.StatusOK {
			t.Fatalf("%s timeline plan: %d %s", role, result.Code, result.Body.String())
		}
	}
	if result := call("DELETE", "/api/team/canvases/canvas-1?revision=2", nil, editorToken); result.Code != http.StatusForbidden {
		t.Fatalf("editor deleted canvas: %d", result.Code)
	}
	if result := call("DELETE", "/api/team/canvases/canvas-1?revision=1", nil, adminToken); result.Code != http.StatusConflict {
		t.Fatalf("admin deleted stale canvas: %d", result.Code)
	}
	if result := call("DELETE", "/api/team/canvases/canvas-1?revision=2", nil, adminToken); result.Code != http.StatusOK {
		t.Fatalf("admin deleted canvas: %d %s", result.Code, result.Body.String())
	}
	if result := call("GET", "/api/team/canvases/canvas-1", nil, body.Data.Session); result.Code != http.StatusNotFound {
		t.Fatalf("deleted canvas remained available: %d", result.Code)
	}
	asset := map[string]any{"id": "asset-1", "kind": "text", "title": "团队素材", "coverUrl": "", "data": map[string]string{"content": "共享内容"}, "tags": []string{}}
	if result := call("POST", "/api/team/assets", map[string]any{"document": asset}, editorToken); result.Code != http.StatusOK {
		t.Fatalf("create asset: %d %s", result.Code, result.Body.String())
	}
	if result := call("GET", "/api/team/assets/asset-1", nil, body.Data.Session); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "团队素材") {
		t.Fatalf("read asset: %d %s", result.Code, result.Body.String())
	}
	if result := call("POST", "/api/team/assets", map[string]any{"document": asset}, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer created asset: %d", result.Code)
	}
	listed := call("GET", "/api/team/assets", nil, editorToken)
	var assets struct {
		Data []struct {
			Revision string `json:"teamRevision"`
		} `json:"data"`
	}
	if err := json.Unmarshal(listed.Body.Bytes(), &assets); listed.Code != http.StatusOK || err != nil || len(assets.Data) != 1 || assets.Data[0].Revision == "" {
		t.Fatalf("asset list: %d %s %v", listed.Code, listed.Body.String(), err)
	}
	edit := map[string]any{"revision": assets.Data[0].Revision, "title": "新素材名", "content": "新文字内容"}
	if result := call("PATCH", "/api/team/assets/asset-1", edit, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer edited asset: %d", result.Code)
	}
	if result := call("PATCH", "/api/team/assets/asset-1", edit, editorToken); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "新文字内容") {
		t.Fatalf("edit asset: %d %s", result.Code, result.Body.String())
	}
	if result := call("PATCH", "/api/team/assets/asset-1", edit, editorToken); result.Code != http.StatusConflict {
		t.Fatalf("stale asset edit: %d %s", result.Code, result.Body.String())
	}
	if result := call("POST", "/api/team/invitations", map[string]any{"role": "admin", "hours": 24}, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer invited an admin: %d", result.Code)
	}
	if result := call("POST", "/api/team/points/grants", map[string]any{"operationId": "viewer-grant", "amount": 99}, body.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("viewer granted points: %d", result.Code)
	}
	if _, _, err := service.GrantPoints(workspace.ID, team.Principal{WorkspaceID: "owner"}, "grant-1", 500, "成本 0.55 元"); err != nil {
		t.Fatal(err)
	}
	balance := call("GET", "/api/team/points", nil, body.Data.Session)
	if balance.Code != http.StatusOK || strings.Contains(balance.Body.String(), "0.55") || strings.Contains(balance.Body.String(), "元") {
		t.Fatalf("member account exposed administrator note: %s", balance.Body.String())
	}
	result := call("POST", "/api/team/points/estimate", map[string]any{"targets": []any{map[string]any{"modelKey": "fixture::video", "kind": "video", "parameters": map[string]string{"vquality": "720p", "seconds": "15", "size": "16:9"}}}}, body.Data.Session)
	if result.Code != http.StatusOK || !strings.Contains(result.Body.String(), "405 积分") {
		t.Fatalf("estimate: %d %s", result.Code, result.Body.String())
	}
	for _, forbidden := range []string{"550000", "apiCost", "0.55", "¥"} {
		if strings.Contains(result.Body.String(), forbidden) {
			t.Fatalf("cost leaked: %s", result.Body.String())
		}
	}
	if err := service.UpdateMember(workspace.ID, body.Data.Member.ID, team.Principal{WorkspaceID: "owner"}, team.RoleViewer, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if result := call("GET", "/api/team/me", nil, body.Data.Session); result.Code != http.StatusUnauthorized {
		t.Fatalf("revoked session: %d", result.Code)
	}
}

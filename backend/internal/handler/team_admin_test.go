package handler

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamAdministrationRequiresTrustedLocalOwner(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Workspace{}, &model.Team{}, &model.TeamMember{}, &model.TeamInvitation{}, &model.TeamSession{}, &model.TeamGroup{}, &model.TeamGroupMember{}, &model.TeamPointAccount{}, &model.TeamPointEvent{}, &model.TeamGenerationCharge{}, &model.TeamMemberPointLimit{}, &model.Task{}, &model.RouteAttempt{}, &model.ApiCallLog{}, &model.ImageSubmission{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	owners := &rateOwners{role: model.UserRoleAdmin}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: func(req *http.Request) bool { return req.Header.Get("X-Test-Trusted") == "yes" }}))
	RegisterTeamAdminRoutes(router.Group("/api"), owners, team.New(db))
	request := func(method, path, body, remote string, headers map[string]string, external bool) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "http://localhost:8080"+path, strings.NewReader(body))
		req.RemoteAddr = remote
		req.Header.Set("Content-Type", "application/json")
		for name, value := range headers {
			req.Header.Set(name, value)
		}
		if external {
			req = WithExternalBusinessPrincipal(req, false)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	trusted := map[string]string{"X-Test-Trusted": "yes"}
	body := `{"name":"制作团队"}`
	for _, item := range []struct {
		remote   string
		headers  map[string]string
		external bool
	}{
		{"127.0.0.1:4000", nil, false},
		{"127.0.0.1:4000", map[string]string{"X-Test-Trusted": "yes", "X-Beeftv-Client": "agent"}, false},
		{"127.0.0.1:4000", trusted, true},
		{"192.0.2.5:4000", trusted, false},
	} {
		if result := request("POST", "/api/teams", body, item.remote, item.headers, item.external); result.Code != http.StatusForbidden {
			t.Fatalf("untrusted team creation: %d", result.Code)
		}
	}
	response := request("POST", "/api/teams", body, "127.0.0.1:4000", trusted, false)
	if response.Code != http.StatusOK {
		t.Fatalf("create: %d %s", response.Code, response.Body.String())
	}
	var envelope struct {
		Data model.Team `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil || envelope.Data.ID == "" {
		t.Fatalf("team response: %s %v", response.Body, err)
	}
	response = request("POST", "/api/teams/"+envelope.Data.ID+"/invitations", `{"role":"viewer","hours":24}`, "127.0.0.1:4000", trusted, false)
	if response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"code"`) || strings.Contains(response.Body.String(), "secretHash") {
		t.Fatalf("invite: %d %s", response.Code, response.Body.String())
	}
	member := model.TeamMember{ID: "member", TeamID: envelope.Data.ID, Login: "editor", DisplayName: "编辑", PasswordHash: "fixture", Role: team.RoleEditor, Active: true}
	if err := db.Create(&member).Error; err != nil {
		t.Fatal(err)
	}
	limitPath := "/api/teams/" + envelope.Data.ID + "/members/member/point-limit"
	if result := request("PUT", limitPath, `{"limit":405,"revision":0}`, "192.0.2.5:4000", trusted, false); result.Code != http.StatusForbidden {
		t.Fatalf("remote limit change accepted: %d %s", result.Code, result.Body.String())
	}
	if result := request("PUT", limitPath, `{"revision":0}`, "127.0.0.1:4000", trusted, false); result.Code != http.StatusBadRequest {
		t.Fatalf("missing limit accepted: %d %s", result.Code, result.Body.String())
	}
	if result := request("PUT", limitPath, `{"limit":405,"revision":0}`, "127.0.0.1:4000", trusted, false); result.Code != http.StatusOK {
		t.Fatalf("owner limit change: %d %s", result.Code, result.Body.String())
	}
	if result := request("PUT", limitPath, `{"limit":null,"revision":0}`, "127.0.0.1:4000", trusted, false); result.Code != http.StatusConflict {
		t.Fatalf("stale limit accepted: %d %s", result.Code, result.Body.String())
	}
	if result := request("PUT", limitPath, `{"limit":null,"revision":1}`, "127.0.0.1:4000", trusted, false); result.Code != http.StatusOK {
		t.Fatalf("owner limit removal: %d %s", result.Code, result.Body.String())
	}
	task := model.Task{ID: "uncertain", UserID: envelope.Data.ID, Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: envelope.Data.ID, MemberID: "member", OperationID: "op", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 10}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	path := "/api/teams/" + envelope.Data.ID + "/generation-costs/charge/resolution"
	resolution := `{"status":"refunded","note":"上游账单确认未收费"}`
	if result := request("POST", path, resolution, "192.0.2.5:4000", trusted, false); result.Code != http.StatusForbidden {
		t.Fatalf("remote review accepted: %d %s", result.Code, result.Body.String())
	}
	if result := request("POST", path, resolution, "127.0.0.1:4000", nil, false); result.Code != http.StatusForbidden {
		t.Fatalf("untrusted review accepted: %d %s", result.Code, result.Body.String())
	}
	if result := request("POST", path, resolution, "127.0.0.1:4000", trusted, false); result.Code != http.StatusOK || !strings.Contains(result.Body.String(), `"status":"refunded"`) {
		t.Fatalf("owner review: %d %s", result.Code, result.Body.String())
	}
	owners.role = model.UserRoleUser
	response = request("GET", "/api/teams", "", "127.0.0.1:4000", trusted, false)
	if response.Code != http.StatusForbidden {
		t.Fatalf("non-admin: %d", response.Code)
	}
}

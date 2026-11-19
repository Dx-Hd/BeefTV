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

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamAccountRegistrationAndTeamLifecycle(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-account.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	router := TeamMemberHandler(service, points.New(db), nil, nil, nil, "owner")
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
	type accountBody struct {
		Data struct {
			User    model.TeamUser     `json:"user"`
			Session string             `json:"session"`
			Teams   []team.AccountTeam `json:"teams"`
		} `json:"data"`
	}
	registered := call("POST", "/api/team/register", map[string]string{"login": "Founder", "displayName": "创始人", "password": "a-secure-passphrase"}, "")
	if registered.Code != http.StatusOK {
		t.Fatalf("register: %d %s", registered.Code, registered.Body.String())
	}
	var account accountBody
	if err := json.Unmarshal(registered.Body.Bytes(), &account); err != nil || account.Data.Session == "" || account.Data.User.Login != "founder" {
		t.Fatalf("register response: %v %s", err, registered.Body.String())
	}
	if strings.Contains(registered.Body.String(), "passwordHash") || strings.Contains(registered.Body.String(), "a-secure-passphrase") {
		t.Fatal("password leaked")
	}
	if result := call("POST", "/api/team/register", map[string]string{"login": "founder", "displayName": "重复", "password": "a-secure-passphrase"}, ""); result.Code != http.StatusConflict {
		t.Fatalf("duplicate register: %d", result.Code)
	}
	if result := call("POST", "/api/team/register", map[string]string{"login": "short", "displayName": "短密码", "password": "short"}, ""); result.Code != http.StatusBadRequest {
		t.Fatalf("invalid register: %d", result.Code)
	}
	if result := call("GET", "/api/team/account/me", nil, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous account: %d", result.Code)
	}
	if result := call("GET", "/api/team/account/me", nil, account.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("account me: %d %s", result.Code, result.Body.String())
	}
	logged := call("POST", "/api/team/account/login", map[string]string{"login": "founder", "password": "a-secure-passphrase"}, "")
	if logged.Code != http.StatusOK {
		t.Fatalf("account login: %d %s", logged.Code, logged.Body.String())
	}
	if result := call("POST", "/api/team/account/login", map[string]string{"login": "founder", "password": "wrong-passphrase"}, ""); result.Code != http.StatusUnauthorized {
		t.Fatalf("wrong password: %d", result.Code)
	}
	created := call("POST", "/api/team/account/teams", map[string]string{"name": "自建团队"}, account.Data.Session)
	if created.Code != http.StatusOK {
		t.Fatalf("create team: %d %s", created.Code, created.Body.String())
	}
	var createdBody struct {
		Data struct {
			Team    model.Team       `json:"team"`
			Member  model.TeamMember `json:"member"`
			Session string           `json:"session"`
		} `json:"data"`
	}
	if err := json.Unmarshal(created.Body.Bytes(), &createdBody); err != nil || createdBody.Data.Session == "" || createdBody.Data.Member.Role != team.RoleAdmin {
		t.Fatalf("create team response: %v %s", err, created.Body.String())
	}
	if result := call("GET", "/api/team/me", nil, createdBody.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("creator member session: %d %s", result.Code, result.Body.String())
	}
	if teams, err := service.List("owner"); err != nil || len(teams) != 1 || teams[0].ID != createdBody.Data.Team.ID {
		t.Fatalf("owner team list: %v %v", teams, err)
	}
	entered := call("POST", "/api/team/account/enter", map[string]string{"teamId": createdBody.Data.Team.ID}, account.Data.Session)
	if entered.Code != http.StatusOK {
		t.Fatalf("enter team: %d %s", entered.Code, entered.Body.String())
	}
	if result := call("POST", "/api/team/account/enter", map[string]string{"teamId": "foreign"}, account.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("foreign enter: %d", result.Code)
	}
	_, invite, err := service.Invite(createdBody.Data.Team.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	joiner := call("POST", "/api/team/register", map[string]string{"login": "joiner", "displayName": "加入者", "password": "a-secure-passphrase"}, "")
	if joiner.Code != http.StatusOK {
		t.Fatalf("joiner register: %d %s", joiner.Code, joiner.Body.String())
	}
	var joinerAccount accountBody
	if err := json.Unmarshal(joiner.Body.Bytes(), &joinerAccount); err != nil {
		t.Fatal(err)
	}
	joined := call("POST", "/api/team/account/join", map[string]string{"invitation": invite}, joinerAccount.Data.Session)
	if joined.Code != http.StatusOK {
		t.Fatalf("account join: %d %s", joined.Code, joined.Body.String())
	}
	var joinedBody struct {
		Data struct {
			Member  model.TeamMember `json:"member"`
			Session string           `json:"session"`
		} `json:"data"`
	}
	if err := json.Unmarshal(joined.Body.Bytes(), &joinedBody); err != nil || joinedBody.Data.Member.Role != team.RoleEditor || joinedBody.Data.Member.UserID != joinerAccount.Data.User.ID {
		t.Fatalf("join response: %v %s", err, joined.Body.String())
	}
	if result := call("GET", "/api/team/me", nil, joinedBody.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("joined member session: %d", result.Code)
	}
	if result := call("POST", "/api/team/account/join", map[string]string{"invitation": invite}, joinerAccount.Data.Session); result.Code != http.StatusBadRequest {
		t.Fatalf("used invitation: %d", result.Code)
	}
	if result := call("GET", "/api/team/account/me", nil, joinerAccount.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("used invitation invalidated account session: %d", result.Code)
	}
	_, secondInvite, err := service.Invite(createdBody.Data.Team.ID, team.Principal{WorkspaceID: "owner"}, team.RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	if result := call("POST", "/api/team/account/join", map[string]string{"invitation": secondInvite}, joinerAccount.Data.Session); result.Code != http.StatusConflict {
		t.Fatalf("double join: %d", result.Code)
	}
	me := call("GET", "/api/team/account/me", nil, joinerAccount.Data.Session)
	if me.Code != http.StatusOK || !strings.Contains(me.Body.String(), createdBody.Data.Team.ID) {
		t.Fatalf("joiner teams: %d %s", me.Code, me.Body.String())
	}
	if result := call("POST", "/api/team/account/logout", nil, account.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("account logout: %d", result.Code)
	}
	if result := call("GET", "/api/team/account/me", nil, account.Data.Session); result.Code != http.StatusUnauthorized {
		t.Fatalf("logged out account alive: %d", result.Code)
	}
	if result := call("GET", "/api/team/me", nil, createdBody.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("member session revoked by account logout: %d", result.Code)
	}
	legacyInvite, legacyCode, err := service.Invite(createdBody.Data.Team.ID, team.Principal{WorkspaceID: "owner"}, team.RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	legacy := call("POST", "/api/team/join", map[string]string{"invitation": legacyCode, "login": "legacy", "displayName": "旧流程", "password": "a-secure-passphrase"}, "")
	if legacy.Code != http.StatusOK {
		t.Fatalf("legacy join: %d %s", legacy.Code, legacy.Body.String())
	}
	legacyLogin := call("POST", "/api/team/login", map[string]string{"teamId": legacyInvite.TeamID, "login": "legacy", "password": "a-secure-passphrase"}, "")
	if legacyLogin.Code != http.StatusOK {
		t.Fatalf("legacy login: %d %s", legacyLogin.Code, legacyLogin.Body.String())
	}
}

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

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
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
	if !account.Data.User.IsSuperAdmin || len(account.Data.User.Permissions) != 4 {
		t.Fatalf("first registered account must be super admin with all 4 system permissions: %+v", account.Data.User)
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
	if joinerAccount.Data.User.IsSuperAdmin || len(joinerAccount.Data.User.Permissions) != 0 {
		t.Fatalf("subsequent account must not get super admin or default system permissions: %+v", joinerAccount.Data.User)
	}
	if result := call("GET", "/api/team/account/system-permissions", nil, joinerAccount.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("non-super-admin listed system permissions: %d %s", result.Code, result.Body.String())
	}
	if result := call("PUT", "/api/team/account/system-permissions/"+joinerAccount.Data.User.ID, map[string]any{"permissions": []string{"channels"}}, joinerAccount.Data.Session); result.Code != http.StatusForbidden {
		t.Fatalf("non-super-admin updated system permissions: %d %s", result.Code, result.Body.String())
	}
	if result := call("GET", "/api/team/account/system-permissions", nil, account.Data.Session); result.Code != http.StatusOK {
		t.Fatalf("super-admin list system permissions: %d %s", result.Code, result.Body.String())
	}
	granted := call("PUT", "/api/team/account/system-permissions/"+joinerAccount.Data.User.ID, map[string]any{"permissions": []string{"points", "channels"}}, account.Data.Session)
	if granted.Code != http.StatusOK {
		t.Fatalf("super-admin grant system permissions: %d %s", granted.Code, granted.Body.String())
	}
	joinerMe := call("GET", "/api/team/account/me", nil, joinerAccount.Data.Session)
	var joinerMeBody accountBody
	if err := json.Unmarshal(joinerMe.Body.Bytes(), &joinerMeBody); err != nil || joinerMeBody.Data.User.IsSuperAdmin || strings.Join(joinerMeBody.Data.User.Permissions, ",") != "channels,points" {
		t.Fatalf("granted permissions not reflected in /me: %+v %v", joinerMeBody.Data.User, err)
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

	tunnelReq := httptest.NewRequest(http.MethodPost, "http://demo.trycloudflare.com/api/team/account/login", nil)
	tunnelReq.RemoteAddr = "127.0.0.1:54321"
	tunnelReq.Host = "demo.trycloudflare.com"
	tunnelReq.Header.Set("Origin", "https://demo.trycloudflare.com")
	tunnelReq.Header.Set("X-Forwarded-Proto", "https")
	if !accountOriginAllowed(tunnelReq) {
		t.Fatal("loopback TLS-terminating proxy origin should be allowed")
	}
	spoofReq := httptest.NewRequest(http.MethodPost, "http://demo.trycloudflare.com/api/team/account/login", nil)
	spoofReq.RemoteAddr = "198.51.100.2:54321"
	spoofReq.Host = "demo.trycloudflare.com"
	spoofReq.Header.Set("Origin", "https://demo.trycloudflare.com")
	spoofReq.Header.Set("X-Forwarded-Proto", "https")
	if accountOriginAllowed(spoofReq) {
		t.Fatal("non-loopback X-Forwarded-Proto spoofing must be rejected")
	}
}

func TestTeamAccountLifecycleAndSystemConfigPermissionMiddleware(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-account-lifecycle.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	service := team.New(db)
	teamRouter := TeamMemberHandler(service, points.New(db), nil, nil, nil, "owner")

	guarded := gin.New()
	guarded.Use(EnforceSystemConfigPermissionMiddleware(service))
	for _, route := range []struct {
		method string
		path   string
	}{
		{http.MethodPut, "/api/workspace/model-config"},
		{http.MethodGet, "/api/settings/reference-storage"},
		{http.MethodGet, "/api/settings/point-rates"},
		{http.MethodGet, "/api/agent-clients"},
	} {
		route := route
		guarded.Handle(route.method, route.path, func(c *gin.Context) {
			c.JSON(http.StatusOK, gin.H{"ok": true})
		})
	}

	callTeam := func(method, path string, payload any, token string) *httptest.ResponseRecorder {
		var body []byte
		if payload != nil {
			body, _ = json.Marshal(payload)
		}
		req := httptest.NewRequest(method, "http://localhost"+path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		res := httptest.NewRecorder()
		teamRouter.ServeHTTP(res, req)
		return res
	}
	callGuarded := func(method, path, accountCookie string) int {
		req := httptest.NewRequest(method, "http://localhost"+path, nil)
		if accountCookie != "" {
			req.AddCookie(&http.Cookie{Name: accountSessionCookie, Value: accountCookie})
		}
		res := httptest.NewRecorder()
		guarded.ServeHTTP(res, req)
		return res.Code
	}

	type accountBody struct {
		Data struct {
			User    model.TeamUser `json:"user"`
			Session string         `json:"session"`
		} `json:"data"`
	}
	var root, member accountBody
	if res := callTeam("POST", "/api/team/register", map[string]string{"login": "root-admin", "displayName": "超管", "password": "initial-pass-1234"}, ""); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &root) != nil {
		t.Fatalf("register root: %d", res.Code)
	}
	if res := callTeam("POST", "/api/team/register", map[string]string{"login": "worker-user", "displayName": "成员", "password": "worker-pass-1234"}, ""); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &member) != nil {
		t.Fatalf("register member: %d", res.Code)
	}

	// Self password change + login verification
	if res := callTeam("POST", "/api/team/account/password", map[string]string{"oldPassword": "wrong-pass-1234", "newPassword": "updated-pass-1234"}, member.Data.Session); res.Code != http.StatusUnauthorized {
		t.Fatalf("wrong old password should be 401, got %d", res.Code)
	}
	if res := callTeam("POST", "/api/team/account/password", map[string]string{"oldPassword": "worker-pass-1234", "newPassword": "updated-pass-1234"}, member.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("change password failed: %d %s", res.Code, res.Body.String())
	}
	if res := callTeam("POST", "/api/team/account/login", map[string]string{"login": "worker-user", "password": "updated-pass-1234"}, ""); res.Code != http.StatusOK {
		t.Fatalf("login with new password failed: %d", res.Code)
	}

	// System config permission middleware enforcement
	if code := callGuarded(http.MethodPut, "/api/workspace/model-config", member.Data.Session); code != http.StatusForbidden {
		t.Fatalf("unprivileged member put model-config = %d, want 403", code)
	}
	if code := callGuarded(http.MethodGet, "/api/settings/point-rates", member.Data.Session); code != http.StatusForbidden {
		t.Fatalf("unprivileged member get point-rates = %d, want 403", code)
	}
	if code := callGuarded(http.MethodGet, "/api/settings/reference-storage", root.Data.Session); code != http.StatusOK {
		t.Fatalf("super-admin get reference-storage = %d, want 200", code)
	}
	if res := callTeam("PUT", "/api/team/account/system-permissions/"+member.Data.User.ID, map[string]any{"permissions": []string{"points"}}, root.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("grant points failed: %d", res.Code)
	}
	if code := callGuarded(http.MethodGet, "/api/settings/point-rates", member.Data.Session); code != http.StatusOK {
		t.Fatalf("granted member get point-rates = %d, want 200", code)
	}
	if code := callGuarded(http.MethodGet, "/api/agent-clients", member.Data.Session); code != http.StatusForbidden {
		t.Fatalf("ungranted member get agent-clients = %d, want 403", code)
	}

	// Open registration toggle
	if res := callTeam("PUT", "/api/team/account/system-permissions-policy", map[string]bool{"registrationClosed": true}, member.Data.Session); res.Code != http.StatusForbidden {
		t.Fatalf("non-super-admin toggled registration policy: %d", res.Code)
	}
	if res := callTeam("PUT", "/api/team/account/system-permissions-policy", map[string]bool{"registrationClosed": true}, root.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("close registration failed: %d", res.Code)
	}
	if res := callTeam("POST", "/api/team/register", map[string]string{"login": "blocked-user", "displayName": "拦截", "password": "blocked-pass-1234"}, ""); res.Code != http.StatusForbidden {
		t.Fatalf("closed registration accepted new signup: %d", res.Code)
	}

	// Super-admin reset password revokes member session; disable revokes login; transfer promotes target
	if res := callTeam("PATCH", "/api/team/account/system-permissions/"+member.Data.User.ID, map[string]any{"newPassword": "admin-reset-1234"}, root.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("admin reset password failed: %d %s", res.Code, res.Body.String())
	}
	if res := callTeam("GET", "/api/team/account/me", nil, member.Data.Session); res.Code != http.StatusUnauthorized {
		t.Fatalf("reset password should revoke existing account session, got %d", res.Code)
	}
	relogged := callTeam("POST", "/api/team/account/login", map[string]string{"login": "worker-user", "password": "admin-reset-1234"}, "")
	if relogged.Code != http.StatusOK {
		t.Fatalf("login with admin-reset password failed: %d", relogged.Code)
	}
	activeFalse := false
	if res := callTeam("PATCH", "/api/team/account/system-permissions/"+member.Data.User.ID, map[string]any{"active": &activeFalse}, root.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("disable user failed: %d", res.Code)
	}
	if res := callTeam("POST", "/api/team/account/login", map[string]string{"login": "worker-user", "password": "admin-reset-1234"}, ""); res.Code != http.StatusUnauthorized {
		t.Fatalf("disabled account login = %d, want 401", res.Code)
	}
	activeTrue := true
	if res := callTeam("PATCH", "/api/team/account/system-permissions/"+member.Data.User.ID, map[string]any{"active": &activeTrue, "transferSuperAdmin": true}, root.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("transfer super-admin failed: %d %s", res.Code, res.Body.String())
	}
	if res := callTeam("GET", "/api/team/account/system-permissions", nil, root.Data.Session); res.Code != http.StatusForbidden {
		t.Fatalf("former super-admin should lose management access, got %d", res.Code)
	}
}

func TestClosedRegistrationEnvSwitchAndAdminProvisioningOnboarding(t *testing.T) {
	gin.SetMode(gin.TestMode)
	t.Setenv("CANVAS_REGISTRATION_ENABLED", "false")
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "closed-reg.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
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
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	service := team.New(db)
	workspace := team.NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	router := TeamMemberHandler(service, points.New(db), workspace, nil, nil, "owner")

	call := func(method, path string, payload any, token string) *httptest.ResponseRecorder {
		t.Helper()
		var body []byte
		if payload != nil {
			body, _ = json.Marshal(payload)
		}
		req := httptest.NewRequest(method, "http://localhost"+path, bytes.NewReader(body))
		req.Header.Set("Content-Type", "application/json")
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		res := httptest.NewRecorder()
		router.ServeHTTP(res, req)
		return res
	}

	// Empty DB still allows bootstrapping the first account as super-admin
	var root struct {
		Data struct {
			User    model.TeamUser `json:"user"`
			Session string         `json:"session"`
		} `json:"data"`
	}
	if res := call("POST", "/api/team/register", map[string]string{"login": "founder", "displayName": "管理员", "password": "founder-pass-1234"}, ""); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &root) != nil {
		t.Fatalf("empty DB super-admin bootstrap failed: %d %s", res.Code, res.Body.String())
	}
	if !root.Data.User.IsSuperAdmin {
		t.Fatalf("first user must be super-admin: %+v", root.Data.User)
	}

	// CANVAS_REGISTRATION_ENABLED=false must surface as registrationClosed=true and block public signups
	var perms struct {
		Data struct {
			RegistrationClosed bool `json:"registrationClosed"`
		} `json:"data"`
	}
	if res := call("GET", "/api/team/account/system-permissions", nil, root.Data.Session); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &perms) != nil || !perms.Data.RegistrationClosed {
		t.Fatalf("expected registrationClosed=true from CANVAS_REGISTRATION_ENABLED=false, got %d %s", res.Code, res.Body.String())
	}
	if res := call("POST", "/api/team/register", map[string]string{"login": "stranger", "displayName": "访客", "password": "stranger-pass-1234"}, ""); res.Code != http.StatusForbidden {
		t.Fatalf("expected stranger registration blocked (403), got %d %s", res.Code, res.Body.String())
	}

	// Root creates team, authorized canvas, and invite
	var createdTeam struct {
		Data struct {
			Team struct {
				ID string `json:"id"`
			} `json:"team"`
			Session string `json:"session"`
		} `json:"data"`
	}
	if res := call("POST", "/api/team/account/teams", map[string]string{"name": "剧本团队"}, root.Data.Session); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &createdTeam) != nil {
		t.Fatalf("create team failed: %d %s", res.Code, res.Body.String())
	}
	if res := call("POST", "/api/team/canvases", map[string]any{"document": map[string]any{"id": "team-board-1", "revision": 0, "title": "授权协作画布", "nodes": []any{}, "connections": []any{}}}, createdTeam.Data.Session); res.Code != http.StatusOK {
		t.Fatalf("create team canvas failed: %d %s", res.Code, res.Body.String())
	}
	_, inviteCode, err := service.Invite(createdTeam.Data.Team.ID, team.Principal{WorkspaceID: "owner"}, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}

	// Unauthenticated create rejected
	if res := call("POST", "/api/team/account/system-permissions/users", map[string]string{"login": "newbie", "displayName": "新人", "password": "newbie-pass-1234"}, ""); res.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous create user = %d, want 401", res.Code)
	}
	// Super-admin provisions brand-new member account
	var provisioned struct {
		Data struct {
			User model.TeamUser `json:"user"`
		} `json:"data"`
	}
	if res := call("POST", "/api/team/account/system-permissions/users", map[string]string{"login": "Newbie", "displayName": "新成员", "password": "newbie-pass-1234"}, root.Data.Session); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &provisioned) != nil {
		t.Fatalf("admin create user failed: %d %s", res.Code, res.Body.String())
	}
	if provisioned.Data.User.Login != "newbie" || provisioned.Data.User.IsSuperAdmin {
		t.Fatalf("unexpected provisioned user: %+v", provisioned.Data.User)
	}
	if res := call("POST", "/api/team/account/system-permissions/users", map[string]string{"login": "newbie", "displayName": "重复", "password": "newbie-pass-1234"}, root.Data.Session); res.Code != http.StatusConflict {
		t.Fatalf("duplicate login = %d, want 409", res.Code)
	}

	// Provisioned newbie logs in, cannot create other users, joins team, opens authorized canvas
	var newbieLogin struct {
		Data struct {
			Session string `json:"session"`
		} `json:"data"`
	}
	if res := call("POST", "/api/team/account/login", map[string]string{"login": "newbie", "password": "newbie-pass-1234"}, ""); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &newbieLogin) != nil {
		t.Fatalf("newbie login failed: %d %s", res.Code, res.Body.String())
	}
	if res := call("POST", "/api/team/account/system-permissions/users", map[string]string{"login": "other", "displayName": "越权", "password": "other-pass-1234"}, newbieLogin.Data.Session); res.Code != http.StatusForbidden {
		t.Fatalf("non-super-admin create user = %d, want 403", res.Code)
	}
	var joined struct {
		Data struct {
			Session string `json:"session"`
		} `json:"data"`
	}
	if res := call("POST", "/api/team/account/join", map[string]string{"invitation": inviteCode}, newbieLogin.Data.Session); res.Code != http.StatusOK || json.Unmarshal(res.Body.Bytes(), &joined) != nil {
		t.Fatalf("newbie join team failed: %d %s", res.Code, res.Body.String())
	}
	if res := call("GET", "/api/team/canvases/team-board-1", nil, joined.Data.Session); res.Code != http.StatusOK || !strings.Contains(res.Body.String(), "授权协作画布") {
		t.Fatalf("newbie open authorized canvas = %d %s", res.Code, res.Body.String())
	}
}

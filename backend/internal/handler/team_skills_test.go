package handler

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"io"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/skills"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamSkillRoutesAuthorizationAndRevisions(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "skills.sqlite")})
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
	if err := db.Create(&model.Workspace{ID: "owner", Name: "fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	members := team.New(db)
	group, err := members.Create("owner", "合成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	join := func(login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invitation, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invitation, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	_, adminToken := join("skill-admin", team.RoleAdmin)
	editor, token := join("skill-editor", team.RoleEditor)
	_, otherToken := join("skill-other", team.RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	var archive bytes.Buffer
	zw := zip.NewWriter(&archive)
	entry, err := zw.Create("SKILL.md")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.WriteString(entry, "# 合成技能\n合成文本"); err != nil {
		t.Fatal(err)
	}
	if err := zw.Close(); err != nil {
		t.Fatal(err)
	}
	var body bytes.Buffer
	form := multipart.NewWriter(&body)
	file, err := form.CreateFormFile("file", "fixture.zip")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.Write(archive.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := form.Close(); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/fixture", &body)
	request.Header.Set("Content-Type", form.FormDataContentType())
	if err := request.ParseMultipartForm(20 << 20); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = request.MultipartForm.RemoveAll() })
	installed, err := local.SkillsDomain().InstallSkillUpload("fixture-author", "zip", request.MultipartForm.File["file"][0], skills.SkillInstallRequest{Name: "合成技能"})
	if err != nil {
		t.Fatal(err)
	}
	generator := team.NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	router := gin.New()
	RegisterTeamSkillRoutes(router.Group("/api/team"), generator)
	call := func(method, path, token string, value any) *httptest.ResponseRecorder {
		t.Helper()
		var raw []byte
		if value != nil {
			raw, err = json.Marshal(value)
			if err != nil {
				t.Fatal(err)
			}
		}
		req := httptest.NewRequest(method, "/api/team/skills"+path, bytes.NewReader(raw))
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	decode := func(response *httptest.ResponseRecorder, value any) {
		t.Helper()
		if response.Code != http.StatusOK {
			t.Fatalf("status=%d body=%s", response.Code, response.Body.String())
		}
		var envelope struct {
			Data json.RawMessage `json:"data"`
		}
		if json.Unmarshal(response.Body.Bytes(), &envelope) != nil || json.Unmarshal(envelope.Data, value) != nil {
			t.Fatalf("invalid response %s", response.Body.String())
		}
	}
	if response := call(http.MethodGet, "/catalog", "", nil); response.Code != http.StatusUnauthorized {
		t.Fatalf("anonymous %d", response.Code)
	}
	if response := call(http.MethodGet, "/candidates", token, nil); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin candidates %d", response.Code)
	}
	var candidates struct {
		Skills []team.TeamSkillItem `json:"skills"`
	}
	decode(call(http.MethodGet, "/candidates", adminToken, nil), &candidates)
	if len(candidates.Skills) != 1 || candidates.Skills[0].SkillID != installed.SkillID {
		t.Fatalf("candidates: %+v", candidates)
	}
	input := team.TeamSkillMutation{MemberID: editor.ID, SkillID: installed.SkillID, VersionID: installed.VersionID, ContentHash: installed.ContentHash}
	if response := call(http.MethodPost, "/grants", token, input); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin grant %d", response.Code)
	}
	if response := call(http.MethodPost, "/grants", adminToken, map[string]any{"memberId": editor.ID, "unknown": true}); response.Code != http.StatusBadRequest {
		t.Fatalf("unknown input %d", response.Code)
	}
	var granted struct {
		Skill team.TeamSkillItem `json:"skill"`
	}
	decode(call(http.MethodPost, "/grants", adminToken, input), &granted)
	if granted.Skill.Revision != 1 || !granted.Skill.Active {
		t.Fatalf("grant: %+v", granted)
	}
	var catalog struct {
		Skills []team.TeamSkillItem `json:"skills"`
	}
	decode(call(http.MethodGet, "/catalog", token, nil), &catalog)
	if len(catalog.Skills) != 1 || catalog.Skills[0].SkillID != installed.SkillID {
		t.Fatalf("catalog: %+v", catalog)
	}
	decode(call(http.MethodGet, "/catalog", otherToken, nil), &catalog)
	if len(catalog.Skills) != 1 || !catalog.Skills[0].Active || catalog.Skills[0].SkillID != installed.SkillID {
		t.Fatalf("same-team member catalog: %+v", catalog)
	}
	revoke := map[string]any{"memberId": editor.ID, "skillId": installed.SkillID, "expectedRevision": 1}
	if response := call(http.MethodPost, "/grants/revoke", token, revoke); response.Code != http.StatusForbidden {
		t.Fatalf("non-admin revoke %d", response.Code)
	}
	decode(call(http.MethodPost, "/grants/revoke", adminToken, revoke), &struct{}{})
	if response := call(http.MethodPost, "/grants/revoke", adminToken, revoke); response.Code != http.StatusConflict {
		t.Fatalf("stale revoke %d %s", response.Code, response.Body.String())
	}
	decode(call(http.MethodGet, "/members/"+editor.ID, adminToken, nil), &catalog)
	if len(catalog.Skills) != 1 || catalog.Skills[0].Active || catalog.Skills[0].Revision != 2 {
		t.Fatalf("revoked grant: %+v", catalog)
	}
}

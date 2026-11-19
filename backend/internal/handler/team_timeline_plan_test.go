package handler

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"reflect"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/editing"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamTimelinePlanAuthenticatedAndSideEffectFree(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "team-plan.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = sqlDB.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.TeamPointAccount{TeamID: "team", Balance: 73}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	tokens := map[string]string{}
	for i, role := range []string{team.RoleAdmin, team.RoleEditor, team.RoleViewer, "unknown", "inactive"} {
		id := role
		member := model.TeamMember{ID: id, TeamID: "team", Login: id, DisplayName: id, Role: role, Active: role != "inactive", PasswordHash: "fixture"}
		if err := db.Create(&member).Error; err != nil {
			t.Fatal(err)
		}
		token := strings.Repeat(string(rune('a'+i)), 43)
		hash := sha256.Sum256([]byte(token))
		if err := db.Create(&model.TeamSession{SecretHash: hex.EncodeToString(hash[:]), MemberID: id, ExpiresAt: time.Now().Add(time.Hour)}).Error; err != nil {
			t.Fatal(err)
		}
		tokens[role] = token
	}
	router := gin.New()
	group := router.Group("/api/team")
	group.Use(func(c *gin.Context) {
		header := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(header, "Bearer ") {
			failTeam(c, team.ErrCredentials)
			c.Abort()
			return
		}
		member, err := service.Authenticate(strings.TrimPrefix(header, "Bearer "))
		if err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		c.Set("team-member", member)
		c.Next()
	})
	registerTeamTimelinePlanRoutes(group)
	req := task.TimelineRenderPlanRequest{
		Timeline: editing.Project{Version: 2, DurationMs: 2000, Tracks: []editing.Track{{ID: "v"}}, Clips: []editing.Clip{{ID: "clip", Kind: "video", NodeID: "node", TrackID: "v", DurationMs: 2000, Volume: 1, DirectMedia: &editing.DirectMedia{StorageKey: "resource:private"}}}},
		Sources:  []editing.SourceMeta{{ID: "node", DurationMs: 4000}},
	}
	body, err := json.Marshal(req)
	if err != nil {
		t.Fatal(err)
	}
	call := func(token string, body []byte) *httptest.ResponseRecorder {
		t.Helper()
		request := httptest.NewRequest(http.MethodPost, "/api/team/timeline/render-plan", bytes.NewReader(body))
		if token != "" {
			request.Header.Set("Authorization", "Bearer "+token)
		}
		recorder := httptest.NewRecorder()
		router.ServeHTTP(recorder, request)
		return recorder
	}
	want, err := task.CompileTimelineRenderPlan("editor", req)
	if err != nil {
		t.Fatal(err)
	}
	for _, role := range []string{team.RoleAdmin, team.RoleEditor, team.RoleViewer} {
		response := call(tokens[role], body)
		if response.Code != http.StatusOK {
			t.Fatalf("%s: %d %s", role, response.Code, response.Body.String())
		}
		var envelope struct {
			Code int          `json:"code"`
			Data editing.Plan `json:"data"`
		}
		if err := json.Unmarshal(response.Body.Bytes(), &envelope); err != nil {
			t.Fatal(err)
		}
		if envelope.Code != 0 || !reflect.DeepEqual(&envelope.Data, want) {
			t.Fatalf("%s: unexpected plan: %+v", role, envelope.Data)
		}
		if strings.Contains(response.Body.String(), "resource:private") || strings.Contains(response.Body.String(), "ffmpeg") {
			t.Fatal("planning leaked source or command")
		}
	}
	for _, tc := range []struct {
		token  string
		status int
	}{{"", 401}, {strings.Repeat("z", 43), 401}, {tokens["inactive"], 401}, {tokens["unknown"], 403}} {
		if response := call(tc.token, body); response.Code != tc.status {
			t.Fatalf("auth: status=%d want=%d", response.Code, tc.status)
		}
	}
	if response := call(tokens[team.RoleEditor], []byte("{")); response.Code != 400 {
		t.Fatalf("invalid JSON: %d", response.Code)
	}
	req.Timeline.Clips = append(req.Timeline.Clips, editing.Clip{ID: "overlap", Kind: "video", NodeID: "other", TrackID: "v", StartMs: 1000, DurationMs: 1000, Volume: 1, DirectMedia: &editing.DirectMedia{StorageKey: "resource:other"}})
	req.Sources = append(req.Sources, editing.SourceMeta{ID: "other", DurationMs: 4000})
	invalid, _ := json.Marshal(req)
	if response := call(tokens[team.RoleEditor], invalid); response.Code != 400 || !strings.Contains(response.Body.String(), "重叠") {
		t.Fatalf("invalid timeline: %d %s", response.Code, response.Body.String())
	}
	if err := db.Where("member_id = ?", team.RoleEditor).Delete(&model.TeamSession{}).Error; err != nil {
		t.Fatal(err)
	}
	if response := call(tokens[team.RoleEditor], body); response.Code != 401 {
		t.Fatalf("revoked: %d", response.Code)
	}
	for _, value := range []any{&model.Task{}, &model.TeamGenerationCharge{}, &model.TeamPointEvent{}} {
		var count int64
		if err := db.Model(value).Count(&count).Error; err != nil || count != 0 {
			t.Fatalf("planning created side effects: %T count=%d err=%v", value, count, err)
		}
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", "team").Error; err != nil || account.Balance != 73 {
		t.Fatalf("balance=%d err=%v", account.Balance, err)
	}
}

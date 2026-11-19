package handler

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

type handlerCatalogFixture struct {
	operations.Domain
	catalog *modelcatalog.CatalogResponse
	calls   int
	err     error
}

func (d *handlerCatalogFixture) AgentModelCatalog() (*modelcatalog.CatalogResponse, error) {
	d.calls++
	return d.catalog, d.err
}

func (d *handlerCatalogFixture) ResolveAssistantGenerationModel(kind, key string) (operations.AssistantGenerationModel, error) {
	return operations.AssistantGenerationModel{ModelKey: key}, nil
}

type handlerCatalogBinder struct{ domain *handlerCatalogFixture }

func (b handlerCatalogBinder) BindDomain(*gorm.DB) operations.Domain { return b.domain }

func TestTeamModelCatalogHTTP(t *testing.T) {
	gin.SetMode(gin.TestMode)
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "fixture.db")), &gorm.Config{Logger: logger.Default.LogMode(logger.Silent)})
	if err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	connection.SetMaxOpenConns(1)
	t.Cleanup(func() { _ = connection.Close() })
	if err := db.AutoMigrate(&model.Workspace{}, &model.Team{}, &model.TeamMember{}, &model.TeamSession{}, &model.TeamInvitation{}, &model.TeamPointAccount{}, &model.SystemSetting{}); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "Fixture"}).Error; err != nil {
		t.Fatal(err)
	}
	service := team.New(db)
	group, err := service.Create("owner", "Team")
	if err != nil {
		t.Fatal(err)
	}
	other, err := service.Create("owner", "Other")
	if err != nil {
		t.Fatal(err)
	}
	_, invitation, err := service.Invite(group.ID, team.Principal{WorkspaceID: "owner"}, team.RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invitation, "viewer", "Viewer", "fixture-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	rates := points.New(db)
	if _, err := rates.SaveImageRates(0, []points.ImageRate{{ModelKey: "channel::picture", Size: "1024x1024", Quality: "medium", PointsPerImage: 4, APICostMicros: 778899}}, "owner"); err != nil {
		t.Fatal(err)
	}
	catalog := modelcatalog.NewCatalogResponse(modelcatalog.CatalogSourceSystem, nil, []modelcatalog.PublicChannelCatalog{{ID: "channel", Models: []modelcatalog.PublicChannelModel{
		{ModelKey: "picture", DisplayName: "Picture", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true, VideoPricing: map[string]any{"price": "fixture-private-price"}},
		{ModelKey: "unpriced", DisplayName: "Unpriced", Capability: "image", Protocol: model.ChannelInterfaceOpenAIImage, Available: true},
	}}})
	domain := &handlerCatalogFixture{catalog: &catalog}
	router := TeamMemberHandler(service, rates, nil, team.NewGeneration(db, handlerCatalogBinder{domain}, nil), nil, "owner")
	request := func(path, token string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodGet, "http://localhost"+path, nil)
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
		}
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	if got := request("/api/team/models", ""); got.Code != http.StatusUnauthorized || domain.calls != 0 {
		t.Fatalf("anonymous request: %d calls=%d", got.Code, domain.calls)
	}
	if got := request("/api/team/models?teamId="+other.ID, token); got.Code != http.StatusForbidden || domain.calls != 0 {
		t.Fatalf("cross-team request: %d calls=%d", got.Code, domain.calls)
	}
	response := request("/api/team/models?teamId="+group.ID, token)
	if response.Code != http.StatusOK || response.Header().Get("Cache-Control") != "no-store" {
		t.Fatalf("viewer request: %d %s", response.Code, response.Body.String())
	}
	var body struct {
		Code int `json:"code"`
		Data struct {
			Models []struct {
				ModelKey    string `json:"modelKey"`
				DisplayName string `json:"displayName"`
				Capability  string `json:"capability"`
				Protocol    string `json:"protocol"`
			} `json:"models"`
		} `json:"data"`
	}
	if err := json.Unmarshal(response.Body.Bytes(), &body); err != nil || body.Code != 0 || len(body.Data.Models) != 1 || body.Data.Models[0].ModelKey != "channel::picture" || body.Data.Models[0].DisplayName != "Picture" || body.Data.Models[0].Capability != "image" || body.Data.Models[0].Protocol != string(model.ChannelInterfaceOpenAIImage) {
		t.Fatalf("catalog response: %s %v", response.Body.String(), err)
	}
	for _, forbidden := range []string{"unpriced", "fixture-private-price", "videoPricing", "apiCost", "778899", "baseUrl", "headers"} {
		if strings.Contains(response.Body.String(), forbidden) {
			t.Fatalf("private or unpriced field %q in %s", forbidden, response.Body.String())
		}
	}
	domain.err = errors.New("fixture-private-error")
	if got := request("/api/team/models", token); got.Code != http.StatusInternalServerError || strings.Contains(got.Body.String(), "fixture-private-error") {
		t.Fatalf("catalog failure response: %d %s", got.Code, got.Body.String())
	}
	domain.err = nil
	calls := domain.calls
	if err := service.UpdateMember(group.ID, member.ID, team.Principal{WorkspaceID: "owner"}, "", teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if got := request("/api/team/models", token); got.Code != http.StatusUnauthorized || domain.calls != calls {
		t.Fatalf("disabled request: %d calls=%d", got.Code, domain.calls)
	}
}

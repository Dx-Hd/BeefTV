package handler

import (
	"context"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type artCritiqueStageFixture struct {
	reserved   bool
	dispatches int
}

func (f *artCritiqueStageFixture) ActiveArtCritiqueRun(string, string, string) (team.ArtCritiqueActiveRun, error) {
	return team.ArtCritiqueActiveRun{State: "missing"}, nil
}

func (f *artCritiqueStageFixture) VerifyArtCritiqueCanvasReport(string, string, string) (team.ArtCritiqueReportVerification, error) {
	return team.ArtCritiqueReportVerification{Status: "unverified"}, nil
}

func (f *artCritiqueStageFixture) ArtCritiqueStageByOperation(token string, _ team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error) {
	if token != "fixture-token" {
		return team.ArtCritiqueReceipt{}, team.ErrForbidden
	}
	return team.ArtCritiqueReceipt{State: "unknown"}, nil
}
func (f *artCritiqueStageFixture) ReserveArtCritiqueStage(token string, _ *team.Generation, _ team.ArtCritiqueStageRequest, _ team.ArtCritiqueStageQuote, confirmed bool) (team.ArtCritiqueReceipt, bool, error) {
	if token != "fixture-token" {
		return team.ArtCritiqueReceipt{}, false, team.ErrForbidden
	}
	if !confirmed {
		return team.ArtCritiqueReceipt{}, false, team.ErrInvalid
	}
	if f.reserved {
		return team.ArtCritiqueReceipt{State: "unknown"}, true, nil
	}
	f.reserved = true
	return team.ArtCritiqueReceipt{State: "ready"}, false, nil
}
func (f *artCritiqueStageFixture) DispatchArtCritiqueStage(context.Context, string, *team.Generation, team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error) {
	f.dispatches++
	return team.ArtCritiqueReceipt{State: "unknown"}, nil
}
func (f *artCritiqueStageFixture) CancelArtCritiqueRun(token string, _ team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error) {
	if token != "fixture-token" {
		return team.ArtCritiqueReceipt{}, team.ErrForbidden
	}
	return team.ArtCritiqueReceipt{State: "unknown"}, nil
}
func (f *artCritiqueStageFixture) ApplyArtCritiqueRun(token string, _ team.ArtCritiqueDeliveryRequest) (team.ArtCritiqueDeliveryReceipt, error) {
	if token != "fixture-token" {
		return team.ArtCritiqueDeliveryReceipt{}, team.ErrForbidden
	}
	return team.ArtCritiqueDeliveryReceipt{}, nil
}

func TestArtCritiqueStageRoutesNeverRedispatchReplay(t *testing.T) {
	gin.SetMode(gin.TestMode)
	service := &artCritiqueStageFixture{}
	router := gin.New()
	RegisterTeamArtCritiqueStageRoutes(router.Group("/api/team"), service, nil)
	request := func(path, body, authorization string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodPost, "/api/team/art-critique/"+path, strings.NewReader(body))
		req.Header.Set("Authorization", authorization)
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	body := `{"request":{},"quote":{},"confirmed":true}`
	if response := request("submit", body, ""); response.Code != http.StatusForbidden {
		t.Fatalf("missing authorization: %d", response.Code)
	}
	if response := request("submit", `{"request":{},"quote":{}}`, "Bearer fixture-token"); response.Code != http.StatusBadRequest {
		t.Fatalf("missing confirmation: %d", response.Code)
	}
	if response := request("submit", `{"request":{},"quote":{},"confirmed":false}`, "Bearer fixture-token"); response.Code != http.StatusBadRequest {
		t.Fatalf("rejected confirmation: %d", response.Code)
	}
	if response := request("submit", body, "Bearer fixture-token"); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"state":"unknown"`) || service.dispatches != 1 {
		t.Fatalf("initial submit: %d %s", response.Code, response.Body.String())
	}
	if response := request("submit", body, "Bearer fixture-token"); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"replayed":true`) || service.dispatches != 1 {
		t.Fatalf("replayed submission: %d %s", response.Code, response.Body.String())
	}
	if response := request("lookup", `{"request":{},"extra":true}`, "Bearer fixture-token"); response.Code != http.StatusBadRequest || service.dispatches != 1 {
		t.Fatalf("invalid lookup: %d", response.Code)
	}
}

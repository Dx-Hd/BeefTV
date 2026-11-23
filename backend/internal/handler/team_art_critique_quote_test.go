package handler

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type artCritiqueQuoteFixture struct{ calls int }

func (s *artCritiqueQuoteFixture) QuoteArtCritiqueStage(token string, _ *team.Generation, request team.ArtCritiqueStageRequest) (team.ArtCritiqueStageQuote, error) {
	s.calls++
	if token != "fixture-token" {
		return team.ArtCritiqueStageQuote{}, team.ErrForbidden
	}
	return team.ArtCritiqueStageQuote{OperationID: request.OperationID, Pricing: points.ArtCritiqueQuote{ModelKey: request.ModelKey, Stage: request.Stage, Points: 7, APICostMicros: 123456}}, nil
}

func TestArtCritiqueTeamQuoteRouteScopesAndHidesCost(t *testing.T) {
	gin.SetMode(gin.TestMode)
	service := &artCritiqueQuoteFixture{}
	router := gin.New()
	RegisterTeamArtCritiqueQuoteRoutes(router.Group("/api/team"), service, nil)
	request := func(body, authorization string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(http.MethodPost, "/api/team/art-critique/quote", strings.NewReader(body))
		req.Header.Set("Authorization", authorization)
		response := httptest.NewRecorder()
		router.ServeHTTP(response, req)
		return response
	}
	body := `{"operationId":"stage-1","modelKey":"fixture::vision","stage":"analyze_art_scene"}`
	if response := request(body, ""); response.Code != http.StatusForbidden {
		t.Fatalf("missing bearer: %d", response.Code)
	}
	if response := request(body, "Bearer fixture-token"); response.Code != http.StatusOK || !strings.Contains(response.Body.String(), `"points":7`) || strings.Contains(response.Body.String(), "123456") || strings.Contains(response.Body.String(), "apiCost") || strings.Contains(response.Body.String(), "fixture-token") {
		t.Fatalf("member quote: %d %s", response.Code, response.Body.String())
	}
	calls := service.calls
	for _, bad := range []string{`{"operationId":"stage-1","imageUrl":"https://untrusted.invalid/image"}`, body + `{}`, `{"system":"` + strings.Repeat("x", 1101<<10) + `"}`} {
		if response := request(bad, "Bearer fixture-token"); response.Code != http.StatusBadRequest {
			t.Fatalf("invalid request accepted: %d", response.Code)
		}
	}
	if service.calls != calls {
		t.Fatal("invalid request reached the quote service")
	}
}

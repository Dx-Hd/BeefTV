package handler

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type teamArtCritiqueQuoteService interface {
	QuoteArtCritiqueStage(string, *team.Generation, team.ArtCritiqueStageRequest) (team.ArtCritiqueStageQuote, error)
}

func RegisterTeamArtCritiqueQuoteRoutes(group gin.IRouter, workspace teamArtCritiqueQuoteService, generation *team.Generation) {
	group.POST("/art-critique/quote", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 1100<<10)
		decoder := json.NewDecoder(c.Request.Body)
		decoder.DisallowUnknownFields()
		var request team.ArtCritiqueStageRequest
		if decoder.Decode(&request) != nil || decoder.Decode(&struct{}{}) != io.EOF {
			failTeam(c, team.ErrInvalid)
			return
		}
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		token := ""
		if strings.HasPrefix(value, "Bearer ") {
			token = strings.TrimSpace(strings.TrimPrefix(value, "Bearer "))
		}
		quote, err := workspace.QuoteArtCritiqueStage(token, generation, request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, quote)
	})
}

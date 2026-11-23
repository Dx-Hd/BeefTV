package handler

import (
	"context"
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type teamArtCritiqueStageService interface {
	ActiveArtCritiqueRun(string, string, string) (team.ArtCritiqueActiveRun, error)
	VerifyArtCritiqueCanvasReport(string, string, string) (team.ArtCritiqueReportVerification, error)
	ArtCritiqueStageByOperation(string, team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error)
	ReserveArtCritiqueStage(string, *team.Generation, team.ArtCritiqueStageRequest, team.ArtCritiqueStageQuote, bool) (team.ArtCritiqueReceipt, bool, error)
	DispatchArtCritiqueStage(context.Context, string, *team.Generation, team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error)
	CancelArtCritiqueRun(string, team.ArtCritiqueStageRequest) (team.ArtCritiqueReceipt, error)
	ApplyArtCritiqueRun(string, team.ArtCritiqueDeliveryRequest) (team.ArtCritiqueDeliveryReceipt, error)
}

func RegisterTeamArtCritiqueStageRoutes(group gin.IRouter, workspace teamArtCritiqueStageService, generation *team.Generation) {
	token := func(c *gin.Context) string {
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(value, "Bearer ") {
			return ""
		}
		return strings.TrimSpace(strings.TrimPrefix(value, "Bearer "))
	}
	decode := func(c *gin.Context, target any) bool {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 1100<<10)
		decoder := json.NewDecoder(c.Request.Body)
		decoder.DisallowUnknownFields()
		if decoder.Decode(target) != nil || decoder.Decode(&struct{}{}) != io.EOF {
			failTeam(c, team.ErrInvalid)
			return false
		}
		return true
	}
	group.GET("/art-critique/models", func(c *gin.Context) {
		models, err := generation.ArtCritiqueModels(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"models": models})
	})
	group.GET("/art-critique/active", func(c *gin.Context) {
		result, err := workspace.ActiveArtCritiqueRun(token(c), c.Query("canvasId"), c.Query("nodeId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/art-critique/report", func(c *gin.Context) {
		result, err := workspace.VerifyArtCritiqueCanvasReport(token(c), c.Query("canvasId"), c.Query("nodeId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/art-critique/lookup", func(c *gin.Context) {
		var body struct {
			Request team.ArtCritiqueStageRequest `json:"request"`
		}
		if !decode(c, &body) {
			return
		}
		receipt, err := workspace.ArtCritiqueStageByOperation(token(c), body.Request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, receipt)
	})
	group.POST("/art-critique/submit", func(c *gin.Context) {
		var body struct {
			Request   team.ArtCritiqueStageRequest `json:"request"`
			Quote     team.ArtCritiqueStageQuote   `json:"quote"`
			Confirmed *bool                        `json:"confirmed"`
		}
		if !decode(c, &body) {
			return
		}
		if body.Confirmed == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		receipt, replayed, err := workspace.ReserveArtCritiqueStage(token(c), generation, body.Request, body.Quote, *body.Confirmed)
		if err != nil {
			failTeam(c, err)
			return
		}
		if !replayed {
			receipt, err = workspace.DispatchArtCritiqueStage(c.Request.Context(), token(c), generation, body.Request)
			if err != nil {
				failTeam(c, err)
				return
			}
		}
		ok(c, gin.H{"receipt": receipt, "replayed": replayed})
	})
	group.POST("/art-critique/resume", func(c *gin.Context) {
		var body struct {
			Request team.ArtCritiqueStageRequest `json:"request"`
		}
		if !decode(c, &body) {
			return
		}
		receipt, err := workspace.DispatchArtCritiqueStage(c.Request.Context(), token(c), generation, body.Request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, receipt)
	})
	group.POST("/art-critique/cancel", func(c *gin.Context) {
		var body struct {
			Request team.ArtCritiqueStageRequest `json:"request"`
		}
		if !decode(c, &body) {
			return
		}
		receipt, err := workspace.CancelArtCritiqueRun(token(c), body.Request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, receipt)
	})
	group.POST("/art-critique/apply", func(c *gin.Context) {
		var body team.ArtCritiqueDeliveryRequest
		if !decode(c, &body) {
			return
		}
		receipt, err := workspace.ApplyArtCritiqueRun(token(c), body)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, receipt)
	})
}

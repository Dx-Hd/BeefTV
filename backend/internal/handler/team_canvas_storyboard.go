package handler

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamCanvasStoryboardRoutes(group gin.IRouter, service *team.Generation) {
	token := func(c *gin.Context) string {
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(value, "Bearer ") {
			return ""
		}
		return strings.TrimSpace(strings.TrimPrefix(value, "Bearer "))
	}
	decode := func(c *gin.Context, value any) bool {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		decoder := json.NewDecoder(c.Request.Body)
		decoder.DisallowUnknownFields()
		if decoder.Decode(value) != nil {
			failTeam(c, team.ErrInvalid)
			return false
		}
		if err := decoder.Decode(&struct{}{}); err != io.EOF {
			failTeam(c, team.ErrInvalid)
			return false
		}
		return true
	}
	group.POST("/storyboard-generation/quote", func(c *gin.Context) {
		var request struct {
			CanvasID        string `json:"canvasId"`
			NodeID          string `json:"nodeId"`
			ModelKey        string `json:"modelKey"`
			MaxOutputTokens int    `json:"maxOutputTokens"`
		}
		if !decode(c, &request) {
			return
		}
		quote, err := service.QuoteStoryboard(token(c), request.CanvasID, request.NodeID, request.ModelKey, request.MaxOutputTokens)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/storyboard-generation/submit", func(c *gin.Context) {
		var request team.StoryboardGenerationRequest
		if !decode(c, &request) {
			return
		}
		receipt, replayed, err := service.SubmitStoryboard(token(c), request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"receipt": receipt, "replayed": replayed})
	})
	group.GET("/storyboard-generation/by-operation/:operationId", func(c *gin.Context) {
		status, err := service.StoryboardByOperation(token(c), c.Param("operationId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, status)
	})
	group.POST("/storyboard-generation/by-operation/:operationId/apply", func(c *gin.Context) {
		var request struct {
			CanvasRevision int64 `json:"canvasRevision"`
		}
		if !decode(c, &request) {
			return
		}
		receipt, replayed, err := service.ApplyStoryboard(token(c), c.Param("operationId"), request.CanvasRevision)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"receipt": receipt, "replayed": replayed})
	})
}

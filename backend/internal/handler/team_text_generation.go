package handler

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamTextGenerationRoutes(group gin.IRouter, service *team.Generation) {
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
	group.GET("/text-models", func(c *gin.Context) {
		models, err := service.TextModels(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"models": models})
	})
	group.POST("/text-generation/quote", func(c *gin.Context) {
		var request struct {
			CanvasID        string `json:"canvasId"`
			NodeID          string `json:"nodeId"`
			MaxOutputTokens int    `json:"maxOutputTokens"`
		}
		if !decode(c, &request) {
			return
		}
		quote, err := service.QuoteText(token(c), request.CanvasID, request.NodeID, request.MaxOutputTokens)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/text-generation/submit", func(c *gin.Context) {
		var request team.TextGenerationRequest
		if !decode(c, &request) {
			return
		}
		charge, replayed, err := service.SubmitText(token(c), request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"charge": charge, "replayed": replayed})
	})
	group.GET("/text-generation/by-operation/:operationId", func(c *gin.Context) {
		charge, err := service.TextByOperation(token(c), c.Param("operationId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"charge": charge})
	})
	group.GET("/text-generation/task/:taskId", func(c *gin.Context) {
		status, err := service.TextStatus(token(c), c.Param("taskId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, status)
	})
	group.POST("/text-generation/task/:taskId/cancel", func(c *gin.Context) {
		if _, err := service.TextStatus(token(c), c.Param("taskId")); err != nil {
			failTeam(c, err)
			return
		}
		if _, err := service.Cancel(c.Request.Context(), token(c), c.Param("taskId")); err != nil {
			failTeam(c, err)
			return
		}
		status, err := service.TextStatus(token(c), c.Param("taskId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, status)
	})
	group.POST("/text-generation/task/:taskId/recover", func(c *gin.Context) {
		charge, text, err := service.RecoverTextResult(token(c), c.Param("taskId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"charge": charge, "text": text})
	})
}

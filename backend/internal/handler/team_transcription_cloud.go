package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamCloudTranscriptionRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	group.GET("/transcription-models", func(c *gin.Context) {
		models, err := workspace.CloudTranscriptionModels(token(c))
		if err != nil {
			failTeamTranscription(c, err)
			return
		}
		ok(c, models)
	})
	group.POST("/canvases/:canvasId/transcription-quotes", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 8<<10)
		var request team.TeamTranscriptionRequest
		if c.ShouldBindJSON(&request) != nil || request.CanvasID != c.Param("canvasId") {
			failTeam(c, team.ErrInvalid)
			return
		}
		quote, err := workspace.QuoteTeamCloudTranscription(c.Request.Context(), token(c), request)
		if err != nil {
			failTeamTranscription(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/canvases/:canvasId/cloud-transcriptions", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 8<<10)
		var request team.TeamCloudTranscriptionConfirm
		if c.ShouldBindJSON(&request) != nil || request.CanvasID != c.Param("canvasId") {
			failTeam(c, team.ErrInvalid)
			return
		}
		view, err := workspace.ConfirmTeamCloudTranscription(token(c), request)
		if err != nil {
			if errors.Is(err, task.ErrTeamCloudTranscriptionFence) {
				c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "data": nil, "msg": err.Error(), "reason": "team_transcription_uncertain"})
				return
			}
			failTeamTranscription(c, err)
			return
		}
		ok(c, view)
	})
	group.GET("/canvases/:canvasId/cloud-transcriptions/:operationId", func(c *gin.Context) {
		view, err := workspace.TeamCloudTranscription(token(c), c.Param("canvasId"), c.Param("operationId"))
		if err != nil {
			failTeamTranscription(c, err)
			return
		}
		ok(c, view)
	})
}

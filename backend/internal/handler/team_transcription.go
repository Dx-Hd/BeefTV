package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamTranscriptionRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	group.POST("/canvases/:canvasId/transcriptions", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 8<<10)
		var request team.TeamTranscriptionRequest
		if c.ShouldBindJSON(&request) != nil || request.CanvasID != c.Param("canvasId") {
			failTeam(c, team.ErrInvalid)
			return
		}
		view, err := workspace.StartTeamTranscription(token(c), request)
		if err != nil {
			failTeamTranscription(c, err)
			return
		}
		ok(c, view)
	})
	group.GET("/canvases/:canvasId/transcriptions/:operationId", func(c *gin.Context) {
		view, err := workspace.TeamTranscription(token(c), c.Param("canvasId"), c.Param("operationId"))
		if err != nil {
			failTeamTranscription(c, err)
			return
		}
		ok(c, view)
	})
}

func failTeamTranscription(c *gin.Context, err error) {
	if errors.Is(err, task.ErrTeamTranscriptionChanged) {
		c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "data": nil, "msg": err.Error(), "reason": "team_transcription_changed"})
		return
	}
	failTeam(c, err)
}

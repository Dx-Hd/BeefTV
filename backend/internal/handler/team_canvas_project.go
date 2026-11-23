package handler

import (
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamCanvasProjectRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	registerTeamCanvasCharacterRoutes(group, workspace, token)
	group.GET("/projects/:projectId/canvas-detail", func(c *gin.Context) {
		result, err := workspace.CanvasProjectDetail(token(c), c.Query("canvasId"), c.Param("projectId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/projects/:projectId/units/:unitId", func(c *gin.Context) {
		unit, err := workspace.CanvasProjectUnit(token(c), c.Query("canvasId"), c.Param("projectId"), c.Param("unitId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"unit": unit})
	})
	group.PATCH("/projects/:projectId/canvas-style", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 1<<20)
		var request struct {
			CanvasID         string  `json:"canvasId"`
			Revision         *int64  `json:"revision"`
			StylePresetID    *string `json:"stylePresetId"`
			StyleProfileJSON *string `json:"styleProfileJson"`
		}
		if c.ShouldBindJSON(&request) != nil || request.Revision == nil || request.StylePresetID == nil || request.StyleProfileJSON == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.UpdateCanvasProjectStyle(token(c), request.CanvasID, c.Param("projectId"), *request.Revision, *request.StylePresetID, *request.StyleProfileJSON)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"project": result})
	})
}

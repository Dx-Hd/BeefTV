package handler

import (
	"encoding/json"
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamCanvasHistoryRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	group.GET("/canvases/:canvasId/history", func(c *gin.Context) {
		result, err := workspace.CanvasHistory(token(c), c.Param("canvasId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/canvases/:canvasId/history/:snapshotId", func(c *gin.Context) {
		snapshot, err := workspace.CanvasHistorySnapshot(token(c), c.Param("canvasId"), c.Param("snapshotId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"snapshot": snapshot, "project": json.RawMessage(snapshot.PayloadJSON)})
	})
	group.POST("/canvases/:canvasId/history/:snapshotId/restore", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var request struct {
			Revision *int64 `json:"revision"`
		}
		if c.ShouldBindJSON(&request) != nil || request.Revision == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.RestoreCanvasHistory(token(c), c.Param("canvasId"), c.Param("snapshotId"), request.Revision)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"project": result})
	})
}

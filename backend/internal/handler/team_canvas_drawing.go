package handler

import (
	"encoding/json"
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamCanvasDrawingRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	group.GET("/canvases/:canvasId/drawings/:drawingId", func(c *gin.Context) {
		drawing, err := workspace.Drawing(token(c), c.Param("canvasId"), c.Param("drawingId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"drawing": drawing})
	})
	group.PUT("/canvases/:canvasId/drawings/:drawingId", func(c *gin.Context) {
		limit, err := workspace.DrawingMaxBodyBytes()
		if err != nil {
			failTeam(c, err)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, limit)
		var request struct {
			Drawing json.RawMessage `json:"drawing"`
		}
		if err := c.ShouldBindJSON(&request); err != nil {
			var maxErr *http.MaxBytesError
			if errors.As(err, &maxErr) {
				failTeam(c, kernel.QuotaExceeded("团队画布和素材数据已达到容量上限，请先删除不需要的内容"))
				return
			}
			failTeam(c, team.ErrInvalid)
			return
		}
		if len(request.Drawing) == 0 {
			failTeam(c, team.ErrInvalid)
			return
		}
		drawing, err := workspace.SaveDrawing(token(c), c.Param("canvasId"), c.Param("drawingId"), request.Drawing)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"drawing": drawing})
	})
	group.DELETE("/canvases/:canvasId/drawings/:drawingId", func(c *gin.Context) {
		if err := workspace.DeleteDrawing(token(c), c.Param("canvasId"), c.Param("drawingId")); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"id": c.Param("drawingId")})
	})
}

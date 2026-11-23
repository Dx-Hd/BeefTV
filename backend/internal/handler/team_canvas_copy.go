package handler

import (
	"io"
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamCanvasCopyRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	group.GET("/canvas-copies/:operationId", func(c *gin.Context) {
		result, err := workspace.CanvasCopyStatus(token(c), c.Param("operationId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/canvas-copies/:operationId", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, team.CanvasCopyMaxBodyBytes)
		raw, err := io.ReadAll(c.Request.Body)
		if err != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.CopyCanvasWithDrawings(token(c), c.Param("operationId"), raw)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
}

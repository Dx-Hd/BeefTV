package handler

import (
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamCanvasCharacterRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, token func(*gin.Context) string) {
	base := "/projects/:projectId"
	group.GET(base+"/characters", func(c *gin.Context) {
		items, err := workspace.CanvasProjectCharacters(token(c), c.Query("canvasId"), c.Param("projectId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"items": items})
	})
	group.GET(base+"/characters/:assetId", func(c *gin.Context) {
		detail, err := workspace.CanvasProjectCharacter(token(c), c.Query("canvasId"), c.Param("projectId"), c.Param("assetId"), c.Query("versionId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
	group.GET(base+"/voice-profiles", func(c *gin.Context) {
		items, err := workspace.CanvasProjectVoiceProfiles(token(c), c.Query("canvasId"), c.Param("projectId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"items": items})
	})
	group.POST(base+"/characters", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req team.CanvasCharacterEdit
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		detail, err := workspace.CreateCanvasProjectCharacter(token(c), c.Param("projectId"), req)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
	group.PATCH(base+"/characters/:assetId", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req team.CanvasCharacterEdit
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		detail, err := workspace.UpdateCanvasProjectCharacter(token(c), c.Param("projectId"), c.Param("assetId"), req)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
	group.PUT(base+"/characters/:assetId/representations", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 128<<10)
		var req team.CanvasCharacterRepresentations
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		detail, err := workspace.ReplaceCanvasCharacterRepresentations(token(c), c.Param("projectId"), c.Param("assetId"), req)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
	group.PUT(base+"/characters/:assetId/voice", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 64<<10)
		var req team.CanvasCharacterVoice
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		detail, err := workspace.BindCanvasCharacterVoice(token(c), c.Param("projectId"), c.Param("assetId"), req)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
	group.DELETE(base+"/characters/:assetId/voice", func(c *gin.Context) {
		detail, err := workspace.UnbindCanvasCharacterVoice(token(c), c.Query("canvasId"), c.Param("projectId"), c.Param("assetId"), c.Query("versionId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, detail)
	})
}

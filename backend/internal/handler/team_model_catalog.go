package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamModelCatalogRoutes(group *gin.RouterGroup, generation *team.Generation, token func(*gin.Context) string) {
	group.GET("/models", func(c *gin.Context) {
		member := c.MustGet("team-member").(model.TeamMember)
		teamID := member.TeamID
		if requested := c.Query("teamId"); requested != "" {
			teamID = requested
		}
		catalog, err := generation.ModelCatalog(token(c), teamID)
		if errors.Is(err, team.ErrCredentials) || errors.Is(err, team.ErrForbidden) {
			failTeam(c, err)
			return
		}
		if err != nil {
			failInternal(c, http.StatusInternalServerError, errors.New("团队模型目录不可用"))
			return
		}
		ok(c, catalog)
	})
}

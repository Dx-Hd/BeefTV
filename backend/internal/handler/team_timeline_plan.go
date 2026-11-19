package handler

import (
	"net/http"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamTimelinePlanRoutes(group *gin.RouterGroup) {
	group.POST("/timeline/render-plan", func(c *gin.Context) {
		value, exists := c.Get("team-member")
		member, valid := value.(model.TeamMember)
		if !exists || !valid || !member.Active || member.ID == "" || member.TeamID == "" {
			failTeam(c, team.ErrCredentials)
			return
		}
		if member.Role != team.RoleAdmin && member.Role != team.RoleEditor && member.Role != team.RoleViewer {
			failTeam(c, team.ErrForbidden)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 64<<20)
		var req task.TimelineRenderPlanRequest
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		plan, err := task.CompileTimelineRenderPlan(member.ID, req)
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, plan)
	})
}

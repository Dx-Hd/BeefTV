package handler

import (
	"encoding/json"
	"net/http"
	"os"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type pointActor func(*gin.Context) (team.Principal, bool)

func registerAccountPointAdministration(accountAPI *gin.RouterGroup, service *team.Service, workspaceID string) {
	routes := accountAPI.Group("/point-admin/teams")
	actor := func(c *gin.Context) (team.Principal, bool) {
		user := c.MustGet("team-user").(model.TeamUser)
		if !user.IsSuperAdmin || user.ID == "" || workspaceID == "" {
			failTeam(c, team.ErrForbidden)
			return team.Principal{}, false
		}
		return team.AccountPointPrincipal(workspaceID, user.ID), true
	}
	routes.GET("", func(c *gin.Context) {
		principal, allowed := actor(c)
		if !allowed {
			return
		}
		items, err := service.PointAdminTeams(principal)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, items)
	})
	teamRoutes := routes.Group("/:teamId")
	teamRoutes.GET("", func(c *gin.Context) {
		principal, allowed := actor(c)
		if !allowed {
			return
		}
		view, err := service.PointAdministration(c.Param("teamId"), principal)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, view)
	})
	registerTeamPointWrites(teamRoutes, service, actor)
}

func localPointActor(admin pointActor, service *team.Service) pointActor {
	return func(c *gin.Context) (team.Principal, bool) {
		workspace, allowed := admin(c)
		if !allowed {
			return team.Principal{}, false
		}
		_, cookieErr := c.Request.Cookie(accountSessionCookie)
		required := strings.EqualFold(strings.TrimSpace(os.Getenv("CANVAS_REQUIRE_ACCOUNT_FOR_ADMIN")), "true")
		if !required && cookieErr != nil && c.GetHeader("Authorization") == "" && c.GetHeader("X-DXTV-Account") == "" {
			return workspace, true
		}
		user, _, valid := requestTeamAccount(c, service)
		if !valid {
			return team.Principal{}, false
		}
		if !user.IsSuperAdmin {
			failTeam(c, team.ErrForbidden)
			return team.Principal{}, false
		}
		return team.AccountPointPrincipal(workspace.WorkspaceID, user.ID), true
	}
}

func registerTeamPointWrites(r gin.IRoutes, service *team.Service, admin pointActor) {
	r.POST("/points/grants", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			OperationID string `json:"operationId"`
			Amount      int64  `json:"amount"`
			Note        string `json:"note"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		event, account, err := service.GrantPoints(c.Param("teamId"), actor, req.OperationID, req.Amount, req.Note)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"event": event, "account": account})
	})
	r.PUT("/members/:memberId/point-limit", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Limit    json.RawMessage `json:"limit"`
			Revision *int64          `json:"revision"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Revision == nil || len(req.Limit) == 0 {
			failTeam(c, team.ErrInvalid)
			return
		}
		var limit *int64
		if json.Unmarshal(req.Limit, &limit) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.SetMemberPointLimit(c.Param("teamId"), c.Param("memberId"), actor, limit, *req.Revision); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
}

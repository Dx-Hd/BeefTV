package handler

import (
	"encoding/json"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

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
	teamRoutes.GET("/ledger", func(c *gin.Context) {
		p, allowed := actor(c)
		if !allowed {
			return
		}
		var req struct {
			Page     int    `form:"page"`
			Size     int    `form:"size"`
			Snapshot int64  `form:"snapshot"`
			From     string `form:"from"`
			Until    string `form:"until"`
			Kind     string `form:"kind"`
			MemberID string `form:"memberId"`
			EventID  string `form:"eventId"`
		}
		req.Page, req.Size = 1, 20
		if c.ShouldBindQuery(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		filter := team.LedgerFilter{Page: req.Page, Size: req.Size, Snapshot: req.Snapshot, Kind: req.Kind, MemberID: req.MemberID, EventID: req.EventID}
		var err error
		if req.From != "" {
			filter.From, err = time.Parse(time.RFC3339Nano, req.From)
			if err != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
		}
		if req.Until != "" {
			filter.Until, err = time.Parse(time.RFC3339Nano, req.Until)
			if err != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
		}
		page, err := service.PointLedger(c.Param("teamId"), p, filter)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, page)
	})
	teamRoutes.POST("/ledger/:eventId/corrections", func(c *gin.Context) {
		p, allowed := actor(c)
		if !allowed {
			return
		}
		var req team.PointCorrection
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		event, err := service.CorrectPointGrant(c.Param("teamId"), c.Param("eventId"), p, req)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, event)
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
			OperationID     string `json:"operationId"`
			Amount          int64  `json:"amount"`
			Note            string `json:"note"`
			ExpectedBalance *int64 `json:"expectedBalance"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		event, account, err := service.GrantPointsAtBalance(c.Param("teamId"), actor, req.OperationID, req.Amount, req.Note, req.ExpectedBalance)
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

func registerMemberPointAvailability(routes gin.IRoutes, service *team.Service) {
	routes.GET("/points/availability", func(c *gin.Context) {
		member := c.MustGet("team-member").(model.TeamMember)
		required, err := strconv.ParseInt(c.DefaultQuery("required", "0"), 10, 64)
		if err != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		view, err := service.AvailablePoints(member.TeamID, member.ID, required)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, view)
	})
}

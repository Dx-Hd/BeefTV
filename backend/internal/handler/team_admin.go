package handler

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"time"

	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"gorm.io/gorm"
)

type TeamEntryStatus struct {
	Enabled       bool   `json:"enabled"`
	PageAvailable bool   `json:"pageAvailable"`
	Secure        bool   `json:"secure"`
	LocalURL      string `json:"localUrl,omitempty"`
	Port          string `json:"port,omitempty"`
}

func RegisterTeamEntryStatus(r gin.IRouter, owners workspaceOwners, status func() TeamEntryStatus) {
	r.GET("/team-entry", func(c *gin.Context) {
		if _, allowed := localWorkspaceAdmin(c, owners, "团队入口仅限本地管理员查看"); !allowed {
			return
		}
		ok(c, status())
	})
}

func RegisterTeamAdminRoutes(r gin.IRouter, owners workspaceOwners, service *team.Service) {
	admin := func(c *gin.Context) (team.Principal, bool) {
		user, allowed := localWorkspaceAdmin(c, owners, "团队管理仅限本地管理员")
		if !allowed {
			return team.Principal{}, false
		}
		return team.Principal{WorkspaceID: user.ID}, true
	}
	r.GET("/teams", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		items, err := service.List(actor.WorkspaceID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, items)
	})
	r.POST("/teams", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := service.Create(actor.WorkspaceID, req.Name)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	r.GET("/teams/:teamId/invitations", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		invitations, err := service.Invitations(c.Param("teamId"), actor)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, invitations)
	})
	r.DELETE("/teams/:teamId/invitations/:invitationId", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		if err := service.RevokeInvitation(c.Param("teamId"), c.Param("invitationId"), actor); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revoked": true})
	})
	r.POST("/teams/:teamId/invitations", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Role  string `json:"role"`
			Hours int    `json:"hours"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Hours < 1 || req.Hours > 720 {
			failTeam(c, team.ErrInvalid)
			return
		}
		invite, secret, err := service.Invite(c.Param("teamId"), actor, req.Role, time.Now().Add(time.Duration(req.Hours)*time.Hour))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"invitation": invite, "code": secret})
	})
	r.GET("/teams/:teamId/generation-costs", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		offset, err := strconv.Atoi(c.DefaultQuery("offset", "0"))
		if err != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		items, err := service.GenerationCosts(c.Param("teamId"), actor, offset)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, items)
	})
	r.POST("/teams/:teamId/generation-costs/:chargeId/resolution", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Status string `json:"status"`
			Note   string `json:"note"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		charge, err := service.ResolveGeneration(c.Param("teamId"), c.Param("chargeId"), actor, req.Status, req.Note)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, charge)
	})
	r.PUT("/teams/:teamId/members/:memberId/point-limit", func(c *gin.Context) {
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
	r.GET("/teams/:teamId/points/usage", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		usage, err := service.MemberPointUsage(c.Param("teamId"), actor)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, usage)
	})
	r.GET("/teams/:teamId/points", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		account, err := service.PointAccount(c.Param("teamId"), actor)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, account)
	})
	r.POST("/teams/:teamId/points/grants", func(c *gin.Context) {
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
	r.GET("/teams/:teamId/members", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		members, err := service.Members(c.Param("teamId"), actor)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, members)
	})
	r.PATCH("/teams/:teamId/members/:memberId", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Role   string `json:"role"`
			Active *bool  `json:"active"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.UpdateMember(c.Param("teamId"), c.Param("memberId"), actor, req.Role, req.Active); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	r.GET("/teams/:teamId/groups", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		groups, members, err := service.Groups(c.Param("teamId"), actor)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"groups": groups, "members": members})
	})
	r.POST("/teams/:teamId/groups", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		group, err := service.CreateGroup(c.Param("teamId"), actor, req.Name)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, group)
	})
	r.PATCH("/teams/:teamId/groups/:groupId", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.RenameGroup(c.Param("teamId"), c.Param("groupId"), actor, req.Name); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	r.DELETE("/teams/:teamId/groups/:groupId", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		if err := service.DeleteGroup(c.Param("teamId"), c.Param("groupId"), actor); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"deleted": true})
	})
	r.PUT("/teams/:teamId/groups/:groupId/members/:memberId", func(c *gin.Context) {
		actor, allowed := admin(c)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Present *bool `json:"present"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Present == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.SetGroupMember(c.Param("teamId"), c.Param("groupId"), c.Param("memberId"), actor, *req.Present); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
}

func failTeam(c *gin.Context, err error) {
	var operationErr *operations.Error
	if errors.As(err, &operationErr) {
		status := operations.HTTPStatus(operationErr.Code)
		if status < http.StatusInternalServerError {
			c.JSON(status, gin.H{"code": status, "data": nil, "msg": operationErr.Message, "reason": operationErr.Reason})
			return
		}
	}
	if errors.Is(err, team.ErrGenerationChanged) {
		c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "data": nil, "msg": err.Error(), "reason": "team_generation_changed"})
		return
	}
	switch {
	case errors.Is(err, team.ErrInvalid):
		fail(c, http.StatusBadRequest, err)
	case errors.Is(err, team.ErrForbidden), errors.Is(err, team.ErrRegistrationClosed):
		fail(c, http.StatusForbidden, err)
	case errors.Is(err, gorm.ErrRecordNotFound):
		fail(c, http.StatusNotFound, errors.New("内容不存在或无权访问"))
	case errors.Is(err, team.ErrInvitation), errors.Is(err, team.ErrCredentials):
		fail(c, http.StatusUnauthorized, err)
	case errors.Is(err, team.ErrLoginTaken), errors.Is(err, team.ErrAccountTaken), errors.Is(err, team.ErrAlreadyMember), errors.Is(err, team.ErrProjectNameTaken), errors.Is(err, team.ErrPointOperationConflict), errors.Is(err, team.ErrGenerationReview):
		fail(c, http.StatusConflict, err)
	case errors.Is(err, team.ErrPointLimit), errors.Is(err, team.ErrGenerationPricing), errors.Is(err, team.ErrGenerationFunds), errors.Is(err, team.ErrGenerationQuota), errors.Is(err, team.ErrGenerationMode), errors.Is(err, team.ErrGenerationImages), errors.Is(err, team.ErrGenerationVideos), errors.Is(err, team.ErrGenerationAudios):
		fail(c, http.StatusBadRequest, err)
	default:
		failService(c, err)
	}
}

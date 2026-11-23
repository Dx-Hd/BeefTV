package handler

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
	"golang.org/x/time/rate"
)

func TeamMemberHandler(service *team.Service, estimates *points.Service, workspace *team.CanvasWorkspace, generation, textGeneration *team.Generation, ownerWorkspaceID string) *gin.Engine {
	router := gin.New()
	router.Use(gin.Recovery(), func(c *gin.Context) {
		c.Header("Cache-Control", "no-store")
		c.Next()
	})
	limiter := rate.NewLimiter(rate.Every(time.Second), 10)
	authAttempt := func(c *gin.Context) bool {
		if !limiter.Allow() {
			fail(c, http.StatusTooManyRequests, nil)
			return false
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		return true
	}
	router.POST("/api/team/join", func(c *gin.Context) {
		if !authAttempt(c) {
			return
		}
		var req struct {
			Invitation  string `json:"invitation"`
			Login       string `json:"login"`
			DisplayName string `json:"displayName"`
			Password    string `json:"password"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		member, token, err := service.Join(req.Invitation, req.Login, req.DisplayName, req.Password)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"member": member, "session": token})
	})
	router.POST("/api/team/login", func(c *gin.Context) {
		if !authAttempt(c) {
			return
		}
		var req struct {
			TeamID   string `json:"teamId"`
			Login    string `json:"login"`
			Password string `json:"password"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		member, token, err := service.Login(req.TeamID, req.Login, req.Password)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"member": member, "session": token})
	})
	router.POST("/api/team/register", func(c *gin.Context) {
		if c.GetHeader("Origin") != "" && !accountOriginAllowed(c.Request) {
			failTeam(c, team.ErrForbidden)
			return
		}
		if !authAttempt(c) {
			return
		}
		var req struct {
			Login       string `json:"login"`
			DisplayName string `json:"displayName"`
			Password    string `json:"password"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		user, token, err := service.Register(req.Login, req.DisplayName, req.Password)
		if err != nil {
			failTeam(c, err)
			return
		}
		teams, err := service.AccountTeams(user.ID)
		if err != nil {
			failTeam(c, err)
			return
		}
		if accountOriginAllowed(c.Request) {
			setAccountSessionCookie(c.Writer, c.Request, token, 30*24*60*60)
		}
		ok(c, gin.H{"user": user, "session": token, "teams": teams})
	})
	router.POST("/api/team/account/login", func(c *gin.Context) {
		if c.GetHeader("Origin") != "" && !accountOriginAllowed(c.Request) {
			failTeam(c, team.ErrForbidden)
			return
		}
		if !authAttempt(c) {
			return
		}
		var req struct {
			Login    string `json:"login"`
			Password string `json:"password"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		user, token, err := service.AccountLogin(req.Login, req.Password)
		if err != nil {
			failTeam(c, err)
			return
		}
		teams, err := service.AccountTeams(user.ID)
		if err != nil {
			failTeam(c, err)
			return
		}
		if accountOriginAllowed(c.Request) {
			setAccountSessionCookie(c.Writer, c.Request, token, 30*24*60*60)
		}
		ok(c, gin.H{"user": user, "session": token, "teams": teams})
	})
	accountAPI := router.Group("/api/team/account")
	accountAPI.Use(func(c *gin.Context) {
		value, fromCookie := accountSessionToken(c.Request)
		if fromCookie && !accountOriginAllowed(c.Request) {
			failTeam(c, team.ErrForbidden)
			c.Abort()
			return
		}
		user, err := service.AuthenticateAccount(value)
		if err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		binding := c.GetHeader("X-DXTV-Account")
		if (binding != "" && binding != user.ID) || (fromCookie && binding == "" && c.Request.Method != http.MethodGet) {
			fail(c, http.StatusConflict, errors.New("账号已切换，请刷新页面"))
			c.Abort()
			return
		}
		c.Set("team-user", user)
		c.Set("team-account-token", value)
		c.Next()
	})
	accountUser := func(c *gin.Context) model.TeamUser { return c.MustGet("team-user").(model.TeamUser) }
	accountToken := func(c *gin.Context) string { return c.MustGet("team-account-token").(string) }
	accountAPI.GET("/me", func(c *gin.Context) {
		user := accountUser(c)
		teams, err := service.AccountTeams(user.ID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"user": user, "teams": teams})
	})
	accountAPI.GET("/system-permissions", func(c *gin.Context) {
		superAdminID, closed, users, err := service.GetSystemPermissionState(accountUser(c).ID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"superAdminUserId": superAdminID, "registrationClosed": closed, "users": users})
	})
	accountAPI.PUT("/system-permissions-policy", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 4<<10)
		var req struct {
			RegistrationClosed bool `json:"registrationClosed"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		closed, err := service.SetRegistrationClosed(accountUser(c).ID, req.RegistrationClosed)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"registrationClosed": closed})
	})
	accountAPI.PUT("/system-permissions/:userId", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Permissions []string `json:"permissions"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		updated, err := service.UpdateSystemPermissionUser(accountUser(c).ID, c.Param("userId"), req.Permissions)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"user": updated})
	})
	accountAPI.PATCH("/system-permissions/:userId", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Active             *bool  `json:"active"`
			NewPassword        string `json:"newPassword"`
			TransferSuperAdmin bool   `json:"transferSuperAdmin"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		updated, err := service.AdminManageAccountUser(accountUser(c).ID, c.Param("userId"), req.Active, req.NewPassword, req.TransferSuperAdmin)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"user": updated})
	})
	accountAPI.POST("/system-permissions/users", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Login       string `json:"login"`
			DisplayName string `json:"displayName"`
			Password    string `json:"password"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		created, err := service.AdminCreateAccountUser(accountUser(c).ID, req.Login, req.DisplayName, req.Password)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"user": created})
	})
	accountAPI.POST("/password", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			OldPassword string `json:"oldPassword"`
			NewPassword string `json:"newPassword"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.ChangeAccountPassword(accountUser(c).ID, req.OldPassword, req.NewPassword); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	accountAPI.POST("/teams", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		created, member, token, err := service.CreateTeamForAccount(accountUser(c).ID, ownerWorkspaceID, req.Name)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"team": created, "member": member, "session": token})
	})
	accountAPI.POST("/enter", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			TeamID string `json:"teamId"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		member, token, err := service.EnterTeam(accountUser(c).ID, req.TeamID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"member": member, "session": token})
	})
	accountAPI.POST("/join", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Invitation string `json:"invitation"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		member, token, err := service.JoinAccount(accountUser(c).ID, req.Invitation)
		if errors.Is(err, team.ErrInvitation) {
			fail(c, http.StatusBadRequest, err)
			return
		}
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"member": member, "session": token})
	})
	accountAPI.POST("/logout", func(c *gin.Context) {
		if err := service.AccountLogout(accountToken(c)); err != nil {
			failTeam(c, err)
			return
		}
		if cookie, err := c.Request.Cookie(accountSessionCookie); err == nil && cookie.Value == accountToken(c) {
			setAccountSessionCookie(c.Writer, c.Request, "", -1)
		}
		ok(c, gin.H{"loggedOut": true})
	})
	memberAPI := router.Group("/api/team")
	memberAPI.Use(func(c *gin.Context) {
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(value, "Bearer ") {
			failTeam(c, team.ErrCredentials)
			c.Abort()
			return
		}
		member, err := service.Authenticate(strings.TrimPrefix(value, "Bearer "))
		if err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		c.Set("team-member", member)
		c.Next()
	})
	registerTeamTimelinePlanRoutes(memberAPI)
	member := func(c *gin.Context) model.TeamMember { return c.MustGet("team-member").(model.TeamMember) }
	token := func(c *gin.Context) string {
		return strings.TrimPrefix(strings.TrimSpace(c.GetHeader("Authorization")), "Bearer ")
	}
	memberAPI.GET("/me", func(c *gin.Context) { ok(c, member(c)) })
	if textGeneration != nil {
		RegisterTeamTextGenerationRoutes(memberAPI, textGeneration)
		RegisterTeamCanvasStoryboardRoutes(memberAPI, textGeneration)
		RegisterTeamSkillRoutes(memberAPI, textGeneration)
	}
	if workspace != nil {
		if textGeneration != nil {
			RegisterTeamArtCritiqueQuoteRoutes(memberAPI, workspace, textGeneration)
			RegisterTeamArtCritiqueStageRoutes(memberAPI, workspace, textGeneration)
		}
		RegisterTeamTranscriptionRoutes(memberAPI, workspace, token)
		RegisterTeamCloudTranscriptionRoutes(memberAPI, workspace, token)
		registerTeamCanvasProjectRoutes(memberAPI, workspace, token)
		registerTeamCanvasHistoryRoutes(memberAPI, workspace, token)
		RegisterTeamCanvasImportRoutes(memberAPI, workspace, token)
		registerTeamCanvasDrawingRoutes(memberAPI, workspace, token)
		registerTeamCanvasCopyRoutes(memberAPI, workspace, token)
		registerTeamWorkflowRoutes(memberAPI, workspace, generation, token)
		if generation != nil {
			registerTeamWorkflowRunRoutes(memberAPI, workspace, generation, token)
		}
		if workspace.MediaEnabled() {
			registerTeamMediaRoutes(memberAPI, workspace, token)
		}
		memberAPI.GET("/assets", func(c *gin.Context) {
			assets, err := workspace.Assets(token(c))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, assets)
		})
		memberAPI.GET("/assets/:assetId", func(c *gin.Context) {
			asset, err := workspace.Asset(token(c), c.Param("assetId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, asset)
		})
		memberAPI.POST("/assets", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, workspace.MaxBodyBytes())
			var req struct {
				Document json.RawMessage `json:"document"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := workspace.CreateAsset(token(c), req.Document)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.PATCH("/assets/:assetId", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 1<<20)
			var req struct {
				Revision string  `json:"revision"`
				Title    string  `json:"title"`
				Content  *string `json:"content"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := workspace.EditAsset(token(c), c.Param("assetId"), req.Revision, req.Title, req.Content)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.GET("/projects", func(c *gin.Context) {
			items, err := workspace.Projects(token(c))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, items)
		})
		memberAPI.POST("/projects", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req struct {
				Name string `json:"name"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := workspace.CreateProject(token(c), req.Name)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.PATCH("/projects/:projectId", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req struct {
				Name     string `json:"name"`
				Revision *int64 `json:"revision"`
			}
			if c.ShouldBindJSON(&req) != nil || req.Revision == nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			if err := workspace.RenameProject(token(c), c.Param("projectId"), req.Name, *req.Revision); err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"updated": true})
		})
		memberAPI.DELETE("/projects/:projectId", func(c *gin.Context) {
			revision, err := strconv.ParseInt(c.Query("revision"), 10, 64)
			if err != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			if err := workspace.DeleteProject(token(c), c.Param("projectId"), revision); err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"deleted": true})
		})
		memberAPI.PUT("/canvases/:canvasId/project", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req struct {
				ProjectID *string `json:"projectId"`
				Revision  *int64  `json:"revision"`
			}
			if c.ShouldBindJSON(&req) != nil || req.ProjectID == nil || req.Revision == nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			document, err := workspace.AssignCanvasProject(token(c), c.Param("canvasId"), *req.ProjectID, *req.Revision)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, document)
		})
		memberAPI.GET("/canvases", func(c *gin.Context) {
			documents, err := workspace.Canvases(token(c))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, documents)
		})
		memberAPI.GET("/canvases/:canvasId/revision", func(c *gin.Context) {
			revision, err := workspace.CanvasRevision(token(c), c.Param("canvasId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"revision": revision})
		})
		memberAPI.GET("/canvases/:canvasId", func(c *gin.Context) {
			document, err := workspace.Canvas(token(c), c.Param("canvasId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, document)
		})
		memberAPI.POST("/canvases", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, workspace.MaxBodyBytes())
			var req struct {
				Document json.RawMessage `json:"document"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := workspace.CreateCanvas(token(c), req.Document)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.DELETE("/canvases/:canvasId", func(c *gin.Context) {
			revision, err := strconv.ParseInt(c.Query("revision"), 10, 64)
			if err != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			if err := workspace.DeleteCanvas(token(c), c.Param("canvasId"), revision); err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"deleted": true})
		})
		memberAPI.PUT("/canvases/:canvasId", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, workspace.MaxBodyBytes())
			var req struct {
				Revision *int64          `json:"revision"`
				Document json.RawMessage `json:"document"`
			}
			if c.ShouldBindJSON(&req) != nil || req.Revision == nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, document, err := workspace.CommitCanvas(token(c), c.Param("canvasId"), *req.Revision, req.Document)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"summary": result, "document": document})
		})
	}
	if generation != nil {
		registerTeamModelCatalogRoutes(memberAPI, generation, token)
		memberAPI.GET("/audio-point-rates", func(c *gin.Context) {
			items, err := estimates.PublicAudioRates()
			if err != nil {
				failService(c, err)
				return
			}
			ok(c, items)
		})
		memberAPI.GET("/image-point-rates", func(c *gin.Context) {
			items, err := estimates.PublicImageRates()
			if err != nil {
				failService(c, err)
				return
			}
			ok(c, items)
		})
		memberAPI.GET("/point-rates", func(c *gin.Context) {
			items, err := estimates.PublicRates()
			if err != nil {
				failService(c, err)
				return
			}
			ok(c, items)
		})
		memberAPI.POST("/generation/task/:taskId/cancel", func(c *gin.Context) {
			result, err := generation.Cancel(c.Request.Context(), token(c), c.Param("taskId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.POST("/generation/task/:taskId/recover-delivery", func(c *gin.Context) {
			result, err := generation.RecoverDelivery(c.Request.Context(), token(c), c.Param("taskId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.POST("/generation/task/:taskId/recover-original", func(c *gin.Context) {
			result, err := generation.RecoverOriginalMedia(c.Request.Context(), token(c), c.Param("taskId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.GET("/generation/task/:taskId", func(c *gin.Context) {
			result, err := generation.StatusByTask(token(c), c.Param("taskId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.GET("/generation/:chargeId", func(c *gin.Context) {
			result, err := generation.Status(token(c), c.Param("chargeId"))
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.GET("/generation/capabilities", func(c *gin.Context) {
			ok(c, gin.H{"batch": true, "advancedAudio": true, "advancedImage": true})
		})
		memberAPI.POST("/generation/batch/quote", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req struct {
				CanvasID string                     `json:"canvasId"`
				Items    []team.GenerationBatchItem `json:"items"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := generation.QuoteBatch(token(c), req.CanvasID, req.Items)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.POST("/generation/batch/submit", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req team.GenerationBatchRequest
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := generation.SubmitBatch(token(c), req)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.POST("/generation/quote", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req struct {
				CanvasID string `json:"canvasId"`
				NodeID   string `json:"nodeId"`
			}
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			result, err := generation.Quote(token(c), req.CanvasID, req.NodeID)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, result)
		})
		memberAPI.POST("/generation/submit", func(c *gin.Context) {
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
			var req team.GenerationRequest
			if c.ShouldBindJSON(&req) != nil {
				failTeam(c, team.ErrInvalid)
				return
			}
			charge, replayed, err := generation.Submit(token(c), req)
			if err != nil {
				failTeam(c, err)
				return
			}
			ok(c, gin.H{"charge": charge, "replayed": replayed})
		})
	}
	memberAPI.POST("/logout", func(c *gin.Context) {
		token := strings.TrimPrefix(strings.TrimSpace(c.GetHeader("Authorization")), "Bearer ")
		if err := service.Logout(token); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"loggedOut": true})
	})
	memberAPI.GET("/members", func(c *gin.Context) {
		actor := member(c)
		items, err := service.Members(actor.TeamID, team.Principal{MemberID: actor.ID})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, items)
	})
	memberAPI.GET("/groups", func(c *gin.Context) {
		actor := member(c)
		groups, members, err := service.Groups(actor.TeamID, team.Principal{MemberID: actor.ID})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"groups": groups, "members": members})
	})
	memberAPI.GET("/invitations", func(c *gin.Context) {
		actor := member(c)
		invitations, err := service.Invitations(actor.TeamID, team.Principal{MemberID: actor.ID})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, invitations)
	})
	memberAPI.DELETE("/invitations/:invitationId", func(c *gin.Context) {
		actor := member(c)
		if err := service.RevokeInvitation(actor.TeamID, c.Param("invitationId"), team.Principal{MemberID: actor.ID}); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revoked": true})
	})
	memberAPI.POST("/invitations", func(c *gin.Context) {
		actor := member(c)
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Role  string `json:"role"`
			Hours int    `json:"hours"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Hours < 1 || req.Hours > 720 {
			failTeam(c, team.ErrInvalid)
			return
		}
		invitation, code, err := service.Invite(actor.TeamID, team.Principal{MemberID: actor.ID}, req.Role, time.Now().Add(time.Duration(req.Hours)*time.Hour))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"invitation": invitation, "code": code})
	})
	memberAPI.PATCH("/members/:memberId", func(c *gin.Context) {
		actor := member(c)
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Role   string `json:"role"`
			Active *bool  `json:"active"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.UpdateMember(actor.TeamID, c.Param("memberId"), team.Principal{MemberID: actor.ID}, req.Role, req.Active); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	memberAPI.POST("/groups", func(c *gin.Context) {
		actor := member(c)
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		group, err := service.CreateGroup(actor.TeamID, team.Principal{MemberID: actor.ID}, req.Name)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, group)
	})
	memberAPI.PATCH("/groups/:groupId", func(c *gin.Context) {
		actor := member(c)
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Name string `json:"name"`
		}
		if c.ShouldBindJSON(&req) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.RenameGroup(actor.TeamID, c.Param("groupId"), team.Principal{MemberID: actor.ID}, req.Name); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	memberAPI.DELETE("/groups/:groupId", func(c *gin.Context) {
		actor := member(c)
		if err := service.DeleteGroup(actor.TeamID, c.Param("groupId"), team.Principal{MemberID: actor.ID}); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"deleted": true})
	})
	memberAPI.PUT("/groups/:groupId/members/:memberId", func(c *gin.Context) {
		actor := member(c)
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var req struct {
			Present *bool `json:"present"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Present == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		if err := service.SetGroupMember(actor.TeamID, c.Param("groupId"), c.Param("memberId"), team.Principal{MemberID: actor.ID}, *req.Present); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"updated": true})
	})
	memberAPI.GET("/points/usage", func(c *gin.Context) {
		actor := member(c)
		usage, err := service.MemberPointUsage(actor.TeamID, team.Principal{MemberID: actor.ID})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, usage)
	})
	memberAPI.GET("/points", func(c *gin.Context) {
		actor := member(c)
		account, err := service.PointAccount(actor.TeamID, team.Principal{MemberID: actor.ID})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, account)
	})
	memberAPI.POST("/points/grants", func(c *gin.Context) {
		actor := member(c)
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
		event, account, err := service.GrantPoints(actor.TeamID, team.Principal{MemberID: actor.ID}, req.OperationID, req.Amount, req.Note)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"event": event, "account": account})
	})
	memberAPI.POST("/points/estimate", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
		var req struct {
			Targets []points.Target `json:"targets"`
		}
		if c.ShouldBindJSON(&req) != nil {
			fail(c, http.StatusBadRequest, team.ErrInvalid)
			return
		}
		result, err := estimates.Estimate(req.Targets)
		if err == nil && generation != nil {
			for i := range result.Items {
				result.Items[i].Text = strings.ReplaceAll(result.Items[i].Text, "积分扣减尚未启用", "生成前需再次确认")
			}
			result.Summary.Text = strings.ReplaceAll(result.Summary.Text, "积分扣减尚未启用", "生成前需再次确认")
		}
		if err != nil {
			if errors.Is(err, points.ErrInvalid) {
				fail(c, http.StatusBadRequest, err)
			} else {
				failService(c, err)
			}
			return
		}
		ok(c, result)
	})
	return router
}

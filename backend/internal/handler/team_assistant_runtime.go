package handler

import (
	"bytes"
	"context"
	"encoding/json"
	"io"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/assistantruntime"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

type teamAssistantRuntimeInput struct {
	CanvasID       string                     `json:"canvasId"`
	SessionID      string                     `json:"sessionId"`
	TurnID         string                     `json:"turnId"`
	RequestID      string                     `json:"requestId"`
	Message        string                     `json:"message"`
	ModelKey       string                     `json:"modelKey"`
	PermissionMode string                     `json:"permissionMode"`
	SelectedNodes  []string                   `json:"selectedNodeIds"`
	Attachments    []team.AssistantAttachment `json:"attachments,omitempty"`
	References     []team.AssistantReference  `json:"references,omitempty"`
}

type teamAssistantRuntimeQuote struct {
	CanvasID        string `json:"canvasId"`
	TurnID          string `json:"turnId"`
	SessionID       string `json:"sessionId"`
	CallID          string `json:"callId"`
	ModelKey        string `json:"modelKey"`
	CanvasRevision  int64  `json:"canvasRevision"`
	ConfigRevision  int64  `json:"configRevision"`
	RateRevision    int64  `json:"rateRevision"`
	Points          int64  `json:"points"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
	Accepted        bool   `json:"accepted"`
}

func RegisterTeamAssistantRuntimeRoutes(parent *gin.RouterGroup, members *team.Service, workspace *team.CanvasWorkspace, pricing *team.Generation, host *assistantruntime.Host) {
	group := parent.Group("/assistant")
	authenticate := func(c *gin.Context) {
		c.Header("Cache-Control", "no-store")
		values := c.Request.Header.Values("Authorization")
		if members == nil || workspace == nil || len(values) != 1 {
			failTeam(c, team.ErrCredentials)
			c.Abort()
			return
		}
		parts := strings.Fields(values[0])
		if len(parts) != 2 || parts[0] != "Bearer" {
			failTeam(c, team.ErrCredentials)
			c.Abort()
			return
		}
		member, err := members.Authenticate(parts[1])
		if err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		c.Set("team-assistant-runtime-member", member)
		c.Set("team-assistant-runtime-token", parts[1])
		c.Next()
	}
	group.Use(authenticate)
	member := func(c *gin.Context) model.TeamMember {
		return c.MustGet("team-assistant-runtime-member").(model.TeamMember)
	}
	token := func(c *gin.Context) string { return c.GetString("team-assistant-runtime-token") }
	bridgeRouter := gin.New()
	bridgeAPI := bridgeRouter.Group("/api/team")
	bridgeAPI.Use(authenticate)
	bridgeAPI.GET("/me", func(c *gin.Context) { ok(c, member(c)) })
	bridgeAPI.GET("/canvases/:canvasId/revision", func(c *gin.Context) {
		revision, err := workspace.CanvasRevision(token(c), c.Param("canvasId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revision": revision})
	})
	bridgeAPI.GET("/text-models", func(c *gin.Context) {
		models, err := pricing.TextModels(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"models": models})
	})
	RegisterTeamAssistantRoutes(bridgeAPI, members, workspace, pricing)
	RegisterTeamAssistantModelDispatchRoutes(bridgeAPI, members, workspace, pricing)
	bridge := &assistantruntime.TeamBridge{Handler: bridgeRouter}
	decode := func(c *gin.Context, target any) bool {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 64<<10)
		raw, err := io.ReadAll(c.Request.Body)
		if err != nil || team.DecodeTeamAssistantRequest(raw, target) != nil {
			failTeam(c, team.ErrInvalid)
			return false
		}
		return true
	}
	auth := func(c *gin.Context, canvasID string) map[string]string {
		if canvasID == "" || canvasID != strings.TrimSpace(canvasID) {
			failTeam(c, team.ErrInvalid)
			return nil
		}
		if _, err := workspace.CanvasRevision(token(c), canvasID); err != nil {
			failTeam(c, err)
			return nil
		}
		owner := member(c)
		return map[string]string{"teamId": owner.TeamID, "memberId": owner.ID, "canvasId": canvasID, "token": token(c)}
	}
	forward := func(c *gin.Context, data map[string]any, streaming bool) {
		if host == nil || pricing == nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"code": 503, "reason": "host_unreachable", "msg": "团队助手暂时不可用"})
			return
		}
		bridgeURL, bridgeToken, err := host.EnsureTeamBridge(bridge)
		if err != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"code": 503, "reason": "host_unreachable", "msg": "团队助手暂时不可用"})
			return
		}
		if _, err := host.EnsureTeam(bridgeURL + "/api"); err != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"code": 503, "reason": "host_start_failed", "msg": "团队助手暂时不可用"})
			return
		}
		data["teamBaseUrl"] = bridgeURL + "/api/team"
		data["teamBridgeToken"] = bridgeToken
		raw, err := json.Marshal(data)
		if err != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		ctx := c.Request.Context()
		endpoint := "/team-assistant/control"
		if streaming {
			ctx = context.WithoutCancel(ctx)
			endpoint = "/team-assistant/chat"
		}
		upstream, err := host.NewChildRequest(ctx, http.MethodPost, endpoint, bytes.NewReader(raw))
		if err != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"code": 503, "reason": "host_unreachable", "msg": "团队助手暂时不可用"})
			return
		}
		upstream.Header.Set("Content-Type", "application/json")
		client := agentHostClient(30 * time.Second)
		if streaming {
			client = assistantChatClient(assistantChatHeaderTimeout)
		}
		response, err := client.Do(upstream)
		if err != nil {
			c.JSON(http.StatusServiceUnavailable, gin.H{"code": 503, "reason": "host_unreachable", "msg": "团队助手暂时不可用"})
			return
		}
		defer response.Body.Close()
		if response.StatusCode != http.StatusOK {
			var failure struct {
				Reason string `json:"reason"`
			}
			_ = json.NewDecoder(io.LimitReader(response.Body, 4096)).Decode(&failure)
			reason := failure.Reason
			if reason == "" || strings.IndexFunc(reason, func(r rune) bool { return !(r >= 'a' && r <= 'z') && r != '_' && !(r >= '0' && r <= '9') }) >= 0 {
				reason = "host_unreachable"
			}
			c.JSON(response.StatusCode, gin.H{"code": response.StatusCode, "reason": reason, "msg": "团队助手暂时不可用，请重新读取对话"})
			return
		}
		if streaming {
			if !strings.HasPrefix(response.Header.Get("Content-Type"), "application/x-ndjson") {
				c.JSON(http.StatusBadGateway, gin.H{"code": 502, "reason": "host_unreachable", "msg": "团队助手连接未完成"})
				return
			}
			c.Header("Content-Type", "application/x-ndjson")
			c.Status(http.StatusOK)
			buffer := make([]byte, 32<<10)
			for {
				n, readErr := response.Body.Read(buffer)
				if n > 0 {
					if _, err := c.Writer.Write(buffer[:n]); err != nil {
						return
					}
					c.Writer.Flush()
				}
				if readErr != nil {
					return
				}
			}
		}
		var result json.RawMessage
		if json.NewDecoder(io.LimitReader(response.Body, 8<<20)).Decode(&result) != nil || len(result) == 0 {
			c.JSON(http.StatusBadGateway, gin.H{"code": 502, "reason": "host_unreachable", "msg": "团队助手响应无效"})
			return
		}
		ok(c, result)
	}
	control := func(c *gin.Context, canvasID, action, sessionID string) {
		binding := auth(c, canvasID)
		if binding == nil {
			return
		}
		forward(c, map[string]any{"auth": binding, "action": action, "sessionId": sessionID}, false)
	}
	group.GET("/status", func(c *gin.Context) { control(c, c.Query("canvasId"), "status", "") })
	group.GET("/sessions", func(c *gin.Context) { control(c, c.Query("canvasId"), "sessions", "") })
	group.GET("/history", func(c *gin.Context) { control(c, c.Query("canvasId"), "history", c.Query("sessionId")) })
	group.POST("/sessions", func(c *gin.Context) {
		var input struct {
			CanvasID string `json:"canvasId"`
		}
		if decode(c, &input) {
			control(c, input.CanvasID, "create", "")
		}
	})
	group.POST("/sessions/activate", func(c *gin.Context) {
		var input struct {
			CanvasID  string `json:"canvasId"`
			SessionID string `json:"sessionId"`
		}
		if decode(c, &input) {
			control(c, input.CanvasID, "activate", input.SessionID)
		}
	})
	group.POST("/chat", func(c *gin.Context) {
		var input teamAssistantRuntimeInput
		if !decode(c, &input) {
			return
		}
		binding := auth(c, input.CanvasID)
		if binding == nil {
			return
		}
		if member(c).Role == team.RoleViewer {
			failTeam(c, team.ErrForbidden)
			return
		}
		scope, err := workspace.RestoreAssistantCanvas(c.Request.Context(), token(c), input.TurnID)
		if err != nil {
			failTeam(c, err)
			return
		}
		info, err := scope.Info(c.Request.Context(), token(c))
		if err != nil || info.CanvasID != input.CanvasID || info.State != "open" ||
			(info.Permission == team.AssistantRead && input.PermissionMode != "read-only") || (info.Permission == team.AssistantEdit && input.PermissionMode != "canvas") {
			failTeam(c, team.ErrForbidden)
			return
		}
		var images []team.AssistantImage
		if len(input.Attachments) > 0 || len(input.References) > 0 {
			if err := scope.BindSession(c.Request.Context(), token(c), input.SessionID); err != nil {
				failTeam(c, err)
				return
			}
			images, err = scope.BindInput(c.Request.Context(), token(c), pricing, input.SessionID, input.Message, input.Attachments, input.References)
			if err != nil {
				failTeam(c, err)
				return
			}
		}
		forward(c, map[string]any{"auth": binding, "input": struct {
			teamAssistantRuntimeInput
			Images []team.AssistantImage `json:"images,omitempty"`
		}{input, images}}, true)
	})
	group.POST("/cancel", func(c *gin.Context) {
		var input struct {
			CanvasID  string `json:"canvasId"`
			SessionID string `json:"sessionId"`
			RequestID string `json:"requestId"`
		}
		if !decode(c, &input) {
			return
		}
		binding := auth(c, input.CanvasID)
		if binding == nil {
			return
		}
		forward(c, map[string]any{"auth": binding, "action": "cancel", "target": gin.H{"sessionId": input.SessionID, "requestId": input.RequestID}}, false)
	})
	group.POST("/chat/confirm", func(c *gin.Context) {
		var input teamAssistantRuntimeQuote
		if !decode(c, &input) {
			return
		}
		binding := auth(c, input.CanvasID)
		if binding == nil {
			return
		}
		if member(c).Role == team.RoleViewer {
			failTeam(c, team.ErrForbidden)
			return
		}
		scope, err := workspace.RestoreAssistantCanvas(c.Request.Context(), token(c), input.TurnID)
		if err != nil {
			failTeam(c, err)
			return
		}
		info, err := scope.Info(c.Request.Context(), token(c))
		if err != nil || info.CanvasID != input.CanvasID || info.State != "open" {
			failTeam(c, team.ErrForbidden)
			return
		}
		quote := gin.H{"turnId": input.TurnID, "sessionId": input.SessionID, "callId": input.CallID, "modelKey": input.ModelKey,
			"canvasRevision": input.CanvasRevision, "configRevision": input.ConfigRevision, "rateRevision": input.RateRevision,
			"points": input.Points, "maxOutputTokens": input.MaxOutputTokens}
		forward(c, map[string]any{"auth": binding, "action": "confirm", "quote": quote, "accepted": input.Accepted}, false)
	})
}

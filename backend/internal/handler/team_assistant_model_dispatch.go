package handler

import (
	"errors"
	"io"
	"mime"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamAssistantModelDispatchRoutes(parent *gin.RouterGroup, members *team.Service, workspace *team.CanvasWorkspace, pricing *team.Generation) {
	group := parent.Group("/assistant/turns/:turnId/model")
	group.Use(func(c *gin.Context) {
		c.Header("Cache-Control", "no-store")
		values := c.Request.Header.Values("Authorization")
		if members == nil || workspace == nil || pricing == nil || len(values) != 1 {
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
		if _, err := members.Authenticate(parts[1]); err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		c.Set("team-assistant-token", parts[1])
		c.Next()
	})
	decode := func(c *gin.Context, value any) bool {
		mediaType, _, err := mime.ParseMediaType(c.GetHeader("Content-Type"))
		if err != nil || mediaType != "application/json" {
			failTeam(c, team.ErrInvalid)
			return false
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, (8<<20)+(16<<10))
		raw, err := io.ReadAll(c.Request.Body)
		if err != nil {
			c.Status(http.StatusRequestEntityTooLarge)
			return false
		}
		if err := team.DecodeTeamAssistantRequest(raw, value); err != nil {
			failTeam(c, err)
			return false
		}
		return true
	}
	resolve := func(c *gin.Context) *team.AssistantCanvas {
		scope, err := workspace.RestoreAssistantCanvas(c.Request.Context(), c.GetString("team-assistant-token"), c.Param("turnId"))
		if err != nil {
			failTeam(c, err)
			return nil
		}
		return scope
	}
	type confirmedRequest struct {
		Request      team.AssistantModelRequest `json:"request"`
		Confirmation team.AssistantModelQuote   `json:"confirmation"`
	}
	group.POST("/reserve", func(c *gin.Context) {
		var request confirmedRequest
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		result, err := scope.ReserveAssistantModel(c.Request.Context(), c.GetString("team-assistant-token"), pricing, request.Request, request.Confirmation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/dispatch", func(c *gin.Context) {
		var request confirmedRequest
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		result, err := scope.DispatchAssistantModel(c.Request.Context(), c.GetString("team-assistant-token"), pricing, request.Request, request.Confirmation)
		if err != nil {
			var notSent generation.RequestNotSentError
			var unknown generation.SubmissionUnknownError
			switch {
			case errors.As(err, &notSent):
				c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "reason": "model_not_sent", "msg": "模型请求未发送，积分已退回"})
			case errors.As(err, &unknown):
				c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "reason": "model_dispatch_pending", "msg": "模型请求结果尚未确认，禁止重复发送"})
			default:
				failTeam(c, err)
			}
			return
		}
		if result.Replayed {
			c.Header("X-Assistant-Replayed", "true")
		}
		c.Data(http.StatusOK, result.ContentType, result.Body)
	})
	group.POST("/cancel", func(c *gin.Context) {
		var request struct {
			CallID string `json:"callId"`
		}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		result, err := scope.CancelAssistantModelReservation(c.Request.Context(), c.GetString("team-assistant-token"), request.CallID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
}

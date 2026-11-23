package handler

import (
	"encoding/json"
	"io"
	"mime"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

// 模型不能持有成员凭据；宿主必须从服务端绑定的回合选择工具请求目标。
func RegisterTeamAssistantRoutes(parent *gin.RouterGroup, members *team.Service, workspace *team.CanvasWorkspace, pricing *team.Generation) {
	group := parent.Group("/assistant")
	group.Use(func(c *gin.Context) {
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
		if _, err := members.Authenticate(parts[1]); err != nil {
			failTeam(c, err)
			c.Abort()
			return
		}
		c.Set("team-assistant-token", parts[1])
		c.Next()
	})
	token := func(c *gin.Context) string { return c.GetString("team-assistant-token") }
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
		scope, err := workspace.RestoreAssistantCanvas(c.Request.Context(), token(c), c.Param("turnId"))
		if err != nil {
			failTeam(c, err)
			return nil
		}
		return scope
	}
	group.GET("/capabilities", func(c *gin.Context) {
		canvasID := c.Query("canvasId")
		descriptors, permission, err := workspace.AssistantDescriptors(c.Request.Context(), token(c), canvasID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"canvasId": canvasID, "permission": permission, "tools": descriptors})
	})
	group.POST("/turns", func(c *gin.Context) {
		var request struct {
			CanvasID   string `json:"canvasId"`
			Permission string `json:"permission"`
		}
		if !decode(c, &request) {
			return
		}
		scope, err := workspace.BindAssistantCanvas(c.Request.Context(), token(c), request.CanvasID, request.Permission)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"turnId": scope.TurnID()})
	})
	group.GET("/turns/:turnId", func(c *gin.Context) {
		scope := resolve(c)
		if scope == nil {
			return
		}
		info, err := scope.Info(c.Request.Context(), token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		if info.State == "closed" {
			ok(c, gin.H{"turn": info, "tools": []any{}})
			return
		}
		descriptors, err := scope.Descriptors(c.Request.Context(), token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"turn": info, "tools": descriptors})
	})
	group.POST("/turns/:turnId/session", func(c *gin.Context) {
		var request struct {
			SessionID string `json:"sessionId"`
		}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		if err := scope.BindSession(c.Request.Context(), token(c), request.SessionID); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"bound": true})
	})
	group.POST("/turns/:turnId/end", func(c *gin.Context) {
		var request struct{}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		if err := scope.End(c.Request.Context(), token(c)); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"closed": true})
	})
	group.POST("/turns/:turnId/tools", func(c *gin.Context) {
		var request struct {
			Operation   string          `json:"operation"`
			OperationID string          `json:"operationId"`
			Params      json.RawMessage `json:"params"`
		}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		result, err := scope.DispatchTool(c.Request.Context(), token(c), request.OperationID, team.AssistantToolCall{Operation: request.Operation, Params: request.Params})
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/turns/:turnId/receipt", func(c *gin.Context) {
		var request struct {
			OperationID string `json:"operationId"`
		}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		receipt, err := scope.ReadReceipt(c.Request.Context(), token(c), request.OperationID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, receipt)
	})
	group.GET("/turns/:turnId/model/calls", func(c *gin.Context) {
		scope := resolve(c)
		if scope == nil {
			return
		}
		statuses, err := scope.ModelCallStatuses(c.Request.Context(), token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"calls": statuses})
	})
	group.POST("/turns/:turnId/model/quote", func(c *gin.Context) {
		var request team.AssistantModelRequest
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		quote, err := scope.QuoteAssistantModel(c.Request.Context(), token(c), pricing, request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/turns/:turnId/model/confirm-quote", func(c *gin.Context) {
		var request struct {
			Request      team.AssistantModelRequest `json:"request"`
			Confirmation team.AssistantModelQuote   `json:"confirmation"`
		}
		if !decode(c, &request) {
			return
		}
		scope := resolve(c)
		if scope == nil {
			return
		}
		quote, err := scope.ConfirmAssistantModelQuote(c.Request.Context(), token(c), pricing, request.Request, request.Confirmation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, quote)
	})
}

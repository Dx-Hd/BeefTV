package handler

import (
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamUpscaleRoutes(group gin.IRouter, service *team.Generation) {
	token := func(c *gin.Context) string {
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(value, "Bearer ") {
			return ""
		}
		return strings.TrimSpace(strings.TrimPrefix(value, "Bearer "))
	}
	decode := func(c *gin.Context, value any) bool {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		decoder := json.NewDecoder(c.Request.Body)
		decoder.DisallowUnknownFields()
		if decoder.Decode(value) != nil {
			failTeam(c, team.ErrInvalid)
			return false
		}
		if err := decoder.Decode(&struct{}{}); err != io.EOF {
			failTeam(c, team.ErrInvalid)
			return false
		}
		return true
	}
	failUpscale := func(c *gin.Context, err error) {
		if errors.Is(err, points.ErrUpscaleRateNotConfigured) || errors.Is(err, generation.ErrTeamUpscaleSource) {
			fail(c, http.StatusBadRequest, err)
			return
		}
		failTeam(c, err)
	}
	group.GET("/upscale/capabilities", func(c *gin.Context) {
		capabilities, err := service.UpscaleCapabilities(token(c))
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, capabilities)
	})
	group.POST("/upscale/batch/quote", func(c *gin.Context) {
		var request team.UpscaleBatchQuoteRequest
		if !decode(c, &request) {
			return
		}
		quote, err := service.QuoteUpscaleBatch(c.Request.Context(), token(c), request)
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/upscale/batch/submit", func(c *gin.Context) {
		var request team.UpscaleBatchRequest
		if !decode(c, &request) {
			return
		}
		result, err := service.SubmitUpscaleBatch(c.Request.Context(), token(c), request)
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/upscale/batch/by-operation/:operationId", func(c *gin.Context) {
		result, err := service.UpscaleBatchByOperation(c.Request.Context(), token(c), c.Param("operationId"))
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/upscale/quote", func(c *gin.Context) {
		var target team.UpscaleTarget
		if !decode(c, &target) {
			return
		}
		quote, err := service.QuoteUpscale(c.Request.Context(), token(c), target)
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, quote)
	})
	group.POST("/upscale/submit", func(c *gin.Context) {
		var request team.UpscaleRequest
		if !decode(c, &request) {
			return
		}
		charge, replayed, err := service.SubmitUpscale(c.Request.Context(), token(c), request)
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, gin.H{"charge": charge, "replayed": replayed})
	})
	group.GET("/upscale/by-operation/:operationId", func(c *gin.Context) {
		charge, err := service.UpscaleByOperation(token(c), c.Param("operationId"))
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, gin.H{"charge": charge})
	})
	group.GET("/upscale/task/:taskId", func(c *gin.Context) {
		status, err := service.StatusByTask(token(c), c.Param("taskId"))
		if err != nil {
			failUpscale(c, err)
			return
		}
		if status.Charge.Kind != "upscale" {
			failUpscale(c, team.ErrGenerationMode)
			return
		}
		ok(c, status)
	})
	group.POST("/upscale/task/:taskId/cancel", func(c *gin.Context) {
		status, err := service.StatusByTask(token(c), c.Param("taskId"))
		if err != nil {
			failUpscale(c, err)
			return
		}
		if status.Charge.Kind != "upscale" {
			failUpscale(c, team.ErrGenerationMode)
			return
		}
		status, err = service.Cancel(c.Request.Context(), token(c), c.Param("taskId"))
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, status)
	})
	group.POST("/upscale/task/:taskId/recover", func(c *gin.Context) {
		status, err := service.RecoverUpscale(c.Request.Context(), token(c), c.Param("taskId"))
		if beeftv.IsMediaTaskNotFound(err) {
			c.JSON(http.StatusConflict, gin.H{"code": http.StatusConflict, "data": nil, "msg": "原超分任务暂时不可查，提交状态仍待核对，请勿重新生成", "reason": "team_upscale_original_unconfirmed"})
			return
		}
		if err != nil {
			failUpscale(c, err)
			return
		}
		ok(c, status)
	})
}

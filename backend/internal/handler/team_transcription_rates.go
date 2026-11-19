package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamTranscriptionPricingRoutes(r gin.IRouter, owners workspaceOwners, pricing *team.TeamTranscriptionPricing) {
	r.GET("/settings/transcription-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := pricing.Load()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/transcription-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var request struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelID         string `json:"modelId"`
				PointsPerMinute *int64 `json:"pointsPerMinute"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&request) != nil || request.Revision == nil || request.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("转写积分定价格式无效"))
			return
		}
		items := make([]team.TeamTranscriptionRate, 0, len(request.Items))
		for _, item := range request.Items {
			if item.PointsPerMinute == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写每分钟积分"))
				return
			}
			items = append(items, team.TeamTranscriptionRate{ModelID: item.ModelID, PointsPerMinute: *item.PointsPerMinute})
		}
		result, err := pricing.Save(*request.Revision, items, user.ID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	r.POST("/settings/transcription-models/refresh", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		items, err := pricing.RefreshCatalog(c.Request.Context(), user.ID)
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, gin.H{"models": items})
	})
}

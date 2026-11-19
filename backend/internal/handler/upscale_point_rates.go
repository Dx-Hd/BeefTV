package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/points"

	"github.com/gin-gonic/gin"
)

type upscalePointRateService interface {
	LoadUpscaleRates() (points.UpscaleRates, error)
	SaveUpscaleRates(int64, []points.UpscaleRate, string) (points.UpscaleRates, error)
}

func RegisterUpscalePointRoutes(r gin.IRouter, owners workspaceOwners, service upscalePointRateService) {
	r.GET("/settings/upscale-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := service.LoadUpscaleRates()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/upscale-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var request struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				MediaType       string `json:"mediaType"`
				Mode            string `json:"mode"`
				Model           string `json:"model"`
				Scale           *int   `json:"scale"`
				OutputFormat    string `json:"outputFormat"`
				MaxSourcePixels *int64 `json:"maxSourcePixels"`
				PointsPerUnit   *int64 `json:"pointsPerUnit"`
				APICostMicros   *int64 `json:"apiCostMicros"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&request) != nil || request.Revision == nil || request.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("超分积分定价格式无效"))
			return
		}
		items := make([]points.UpscaleRate, 0, len(request.Items))
		for _, item := range request.Items {
			if item.Scale == nil || item.MaxSourcePixels == nil || item.PointsPerUnit == nil || item.APICostMicros == nil {
				fail(c, http.StatusBadRequest, errors.New("请完整填写超分参数、像素档位、积分和 API 成本"))
				return
			}
			items = append(items, points.UpscaleRate{MediaType: item.MediaType, Mode: item.Mode, Model: item.Model, Scale: *item.Scale, OutputFormat: item.OutputFormat, MaxSourcePixels: *item.MaxSourcePixels, PointsPerUnit: *item.PointsPerUnit, APICostMicros: *item.APICostMicros})
		}
		result, err := service.SaveUpscaleRates(*request.Revision, items, user.ID)
		if errors.Is(err, points.ErrConflict) {
			fail(c, http.StatusConflict, err)
			return
		}
		if errors.Is(err, points.ErrInvalid) {
			fail(c, http.StatusBadRequest, err)
			return
		}
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
}

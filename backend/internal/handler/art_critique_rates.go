package handler

import (
	"errors"
	"net/http"

	"infinite-canvas/backend/internal/points"

	"github.com/gin-gonic/gin"
)

type artCritiqueRateService interface {
	LoadArtCritiqueRates() (points.ArtCritiqueRates, error)
	SaveArtCritiqueRates(int64, []points.ArtCritiqueRate, string) (points.ArtCritiqueRates, error)
}

func RegisterArtCritiqueRateRoutes(r gin.IRouter, owners workspaceOwners, service artCritiqueRateService) {
	r.GET("/settings/art-critique-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := service.LoadArtCritiqueRates()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/art-critique-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelKey        string `json:"modelKey"`
				Stage           string `json:"stage"`
				PointsPerCall   *int64 `json:"pointsPerCall"`
				APICostMicros   *int64 `json:"apiCostMicros"`
				MaxOutputTokens *int   `json:"maxOutputTokens"`
				MaxRequestBytes *int   `json:"maxRequestBytes"`
				MaxImageBytes   *int64 `json:"maxImageBytes"`
				MaxImagePixels  *int64 `json:"maxImagePixels"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Revision == nil || req.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("审美批改积分定价格式无效"))
			return
		}
		items := make([]points.ArtCritiqueRate, 0, len(req.Items))
		for _, item := range req.Items {
			if item.PointsPerCall == nil || item.APICostMicros == nil || item.MaxOutputTokens == nil || item.MaxRequestBytes == nil || item.MaxImageBytes == nil || item.MaxImagePixels == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写积分、API 成本和请求上限"))
				return
			}
			items = append(items, points.ArtCritiqueRate{ModelKey: item.ModelKey, Stage: item.Stage, PointsPerCall: *item.PointsPerCall, APICostMicros: *item.APICostMicros, MaxOutputTokens: *item.MaxOutputTokens, MaxRequestBytes: *item.MaxRequestBytes, MaxImageBytes: *item.MaxImageBytes, MaxImagePixels: *item.MaxImagePixels})
		}
		result, err := service.SaveArtCritiqueRates(*req.Revision, items, user.ID)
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

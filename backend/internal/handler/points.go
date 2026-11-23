package handler

import (
	"errors"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"

	"github.com/gin-gonic/gin"
)

type pointRateService interface {
	Load() (points.Rates, error)
	Save(int64, []points.Rate, string) (points.Rates, error)
	LoadImageRates() (points.ImageRates, error)
	SaveImageRates(int64, []points.ImageRate, string) (points.ImageRates, error)
	LoadAudioRates() (points.AudioRates, error)
	SaveAudioRates(int64, []points.AudioRate, string) (points.AudioRates, error)
	LoadTextRates() (points.TextRates, error)
	SaveTextRates(int64, []points.TextRate, string) (points.TextRates, error)
	Estimate([]points.Target) (points.Result, error)
}

func RegisterPointRoutes(r gin.IRouter, owners workspaceOwners, service pointRateService) {
	r.GET("/settings/text-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := service.LoadTextRates()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/text-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelKey        string `json:"modelKey"`
				PointsPerCall   *int64 `json:"pointsPerCall"`
				MaxOutputTokens *int   `json:"maxOutputTokens"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Revision == nil || req.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("文本积分定价格式无效"))
			return
		}
		items := make([]points.TextRate, 0, len(req.Items))
		for _, item := range req.Items {
			if item.PointsPerCall == nil || item.MaxOutputTokens == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写每次积分和输出上限"))
				return
			}
			items = append(items, points.TextRate{ModelKey: item.ModelKey, PointsPerCall: *item.PointsPerCall, MaxOutputTokens: *item.MaxOutputTokens})
		}
		result, err := service.SaveTextRates(*req.Revision, items, user.ID)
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
	r.GET("/settings/audio-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := service.LoadAudioRates()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/audio-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelKey                 string `json:"modelKey"`
				Voice                    string `json:"voice"`
				Format                   string `json:"format"`
				PointsPerThousand        *int64 `json:"pointsPerThousand"`
				APICostMicrosPerThousand *int64 `json:"apiCostMicrosPerThousand"`
				AdvancedRates            []struct {
					AudioSpeed               string `json:"audioSpeed"`
					AudioPitch               string `json:"audioPitch"`
					AudioVolume              string `json:"audioVolume"`
					ReferenceAudios          *int   `json:"referenceAudios"`
					SamePrice                *bool  `json:"samePrice"`
					PointsPerThousand        *int64 `json:"pointsPerThousand"`
					APICostMicrosPerThousand *int64 `json:"apiCostMicrosPerThousand"`
				} `json:"advancedRates"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Revision == nil || req.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("积分定价格式无效"))
			return
		}
		items := make([]points.AudioRate, 0, len(req.Items))
		for _, item := range req.Items {
			if item.PointsPerThousand == nil || item.APICostMicrosPerThousand == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写每千字符积分和 API 成本"))
				return
			}
			advanced := make([]points.AudioAdvancedRate, 0, len(item.AdvancedRates))
			for _, variant := range item.AdvancedRates {
				if variant.ReferenceAudios == nil || variant.SamePrice == nil || (!*variant.SamePrice && (variant.PointsPerThousand == nil || variant.APICostMicrosPerThousand == nil)) {
					fail(c, http.StatusBadRequest, errors.New("请填写配音组合的参考音频数量、定价方式及积分和 API 成本"))
					return
				}
				entry := points.AudioAdvancedRate{AudioSpeed: variant.AudioSpeed, AudioPitch: variant.AudioPitch, AudioVolume: variant.AudioVolume, ReferenceAudios: *variant.ReferenceAudios, SamePrice: *variant.SamePrice}
				if !entry.SamePrice {
					entry.PointsPerThousand, entry.APICostMicrosPerThousand = *variant.PointsPerThousand, *variant.APICostMicrosPerThousand
				}
				advanced = append(advanced, entry)
			}
			items = append(items, points.AudioRate{ModelKey: item.ModelKey, Voice: item.Voice, Format: item.Format, PointsPerThousand: *item.PointsPerThousand, APICostMicrosPerThousand: *item.APICostMicrosPerThousand, AdvancedRates: advanced})
		}
		result, err := service.SaveAudioRates(*req.Revision, items, user.ID)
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
	r.GET("/settings/image-point-rates", func(c *gin.Context) {
		if _, allowed := pointRateAdmin(c, owners); !allowed {
			return
		}
		result, err := service.LoadImageRates()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/image-point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelKey            string `json:"modelKey"`
				Size                string `json:"size"`
				Quality             string `json:"quality"`
				PointsPerImage      *int64 `json:"pointsPerImage"`
				APICostMicros       *int64 `json:"apiCostMicros"`
				AllowReferenceImage bool   `json:"allowReferenceImage"`
				ReferenceRates      []struct {
					ReferenceImages int    `json:"referenceImages"`
					PointsPerImage  *int64 `json:"pointsPerImage"`
					APICostMicros   *int64 `json:"apiCostMicros"`
				} `json:"referenceRates"`
				AdvancedRates []struct {
					ReferenceImages       int    `json:"referenceImages"`
					HasMask               bool   `json:"hasMask"`
					TransparentBackground bool   `json:"transparentBackground"`
					PointsPerImage        *int64 `json:"pointsPerImage"`
					APICostMicros         *int64 `json:"apiCostMicros"`
				} `json:"advancedRates"`
			} `json:"items"`
		}
		if c.ShouldBindJSON(&req) != nil || req.Revision == nil || req.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("积分定价格式无效"))
			return
		}
		items := make([]points.ImageRate, 0, len(req.Items))
		for _, item := range req.Items {
			if item.PointsPerImage == nil || item.APICostMicros == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写每张积分和 API 成本"))
				return
			}
			references := make([]points.ImageReferenceRate, 0, len(item.ReferenceRates))
			for _, reference := range item.ReferenceRates {
				if reference.PointsPerImage == nil || reference.APICostMicros == nil {
					fail(c, http.StatusBadRequest, errors.New("请填写多参考图的积分和 API 成本"))
					return
				}
				references = append(references, points.ImageReferenceRate{ReferenceImages: reference.ReferenceImages, PointsPerImage: *reference.PointsPerImage, APICostMicros: *reference.APICostMicros})
			}
			advanced := make([]points.ImageAdvancedRate, 0, len(item.AdvancedRates))
			for _, variant := range item.AdvancedRates {
				if variant.PointsPerImage == nil || variant.APICostMicros == nil {
					fail(c, http.StatusBadRequest, errors.New("请填写蒙版和透明背景组合的积分与 API 成本"))
					return
				}
				advanced = append(advanced, points.ImageAdvancedRate{ReferenceImages: variant.ReferenceImages, HasMask: variant.HasMask, TransparentBackground: variant.TransparentBackground, PointsPerImage: *variant.PointsPerImage, APICostMicros: *variant.APICostMicros})
			}
			items = append(items, points.ImageRate{ModelKey: item.ModelKey, Size: item.Size, Quality: item.Quality, PointsPerImage: *item.PointsPerImage, APICostMicros: *item.APICostMicros, AllowReferenceImage: item.AllowReferenceImage, ReferenceRates: references, AdvancedRates: advanced})
		}
		result, err := service.SaveImageRates(*req.Revision, items, user.ID)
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
	r.GET("/settings/point-rates", func(c *gin.Context) {
		if _, ok := pointRateAdmin(c, owners); !ok {
			return
		}
		result, err := service.Load()
		if err != nil {
			failService(c, err)
			return
		}
		ok(c, result)
	})
	r.PUT("/settings/point-rates", func(c *gin.Context) {
		user, allowed := pointRateAdmin(c, owners)
		if !allowed {
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 256<<10)
		var req struct {
			Revision *int64 `json:"revision"`
			Items    []struct {
				ModelKey             string `json:"modelKey"`
				Resolution           string `json:"resolution"`
				PointsPerSecond      *int64 `json:"pointsPerSecond"`
				APICostMicros        *int64 `json:"apiCostMicros"`
				AllowPortrait        bool   `json:"allowPortrait"`
				AllowGenerateAudio   bool   `json:"allowGenerateAudio"`
				AllowImageReferences bool   `json:"allowImageReferences"`
				AllowVideoReferences bool   `json:"allowVideoReferences"`
				AllowAudioReferences bool   `json:"allowAudioReferences"`
				ReferenceRates       []struct {
					ReferenceImages int    `json:"referenceImages"`
					ReferenceVideos int    `json:"referenceVideos"`
					ReferenceAudios int    `json:"referenceAudios"`
					GenerateAudio   bool   `json:"generateAudio"`
					PointsPerSecond *int64 `json:"pointsPerSecond"`
					APICostMicros   *int64 `json:"apiCostMicros"`
				} `json:"referenceRates"`
			} `json:"items"`
		}
		if err := c.ShouldBindJSON(&req); err != nil || req.Revision == nil || req.Items == nil {
			fail(c, http.StatusBadRequest, errors.New("积分定价格式无效"))
			return
		}
		items := make([]points.Rate, 0, len(req.Items))
		for _, item := range req.Items {
			if item.PointsPerSecond == nil || item.APICostMicros == nil {
				fail(c, http.StatusBadRequest, errors.New("请填写每秒积分和 API 成本"))
				return
			}
			references := make([]points.VideoReferenceRate, 0, len(item.ReferenceRates))
			for _, reference := range item.ReferenceRates {
				if reference.PointsPerSecond == nil || reference.APICostMicros == nil {
					fail(c, http.StatusBadRequest, errors.New("请填写参考组合的每秒积分和 API 成本"))
					return
				}
				references = append(references, points.VideoReferenceRate{ReferenceImages: reference.ReferenceImages, ReferenceVideos: reference.ReferenceVideos, ReferenceAudios: reference.ReferenceAudios, GenerateAudio: reference.GenerateAudio, PointsPerSecond: *reference.PointsPerSecond, APICostMicros: *reference.APICostMicros})
			}
			items = append(items, points.Rate{ModelKey: item.ModelKey, Resolution: item.Resolution, PointsPerSecond: *item.PointsPerSecond, APICostMicros: *item.APICostMicros, AllowPortrait: item.AllowPortrait, AllowGenerateAudio: item.AllowGenerateAudio, AllowImageReferences: item.AllowImageReferences, AllowVideoReferences: item.AllowVideoReferences, AllowAudioReferences: item.AllowAudioReferences, ReferenceRates: references})
		}
		result, err := service.Save(*req.Revision, items, user.ID)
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
	if binder, available := owners.(operations.DomainBinder); available {
		r.POST("/settings/catalog-price-reference", func(c *gin.Context) {
			if _, allowed := pointRateAdmin(c, owners); !allowed {
				return
			}
			c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
			var req struct {
				Targets []operations.EstimateTarget `json:"targets"`
			}
			if c.ShouldBindJSON(&req) != nil || len(req.Targets) < 1 || len(req.Targets) > 2000 {
				fail(c, http.StatusBadRequest, errors.New("渠道参考价格请求格式无效"))
				return
			}
			for _, item := range req.Targets {
				if (item.Kind != "image" && item.Kind != "video" && item.Kind != "audio") || item.ReferenceImages < 0 || item.ReferenceVideos < 0 {
					fail(c, http.StatusBadRequest, errors.New("渠道参考价格请求格式无效"))
					return
				}
			}
			ok(c, operations.EstimatePublishedCatalogCost(binder.BindDomain(nil), req.Targets))
		})
	}
	r.POST("/points/estimate", func(c *gin.Context) {
		if _, err := currentUser(c, owners); err != nil {
			failService(c, err)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
		var req struct {
			Targets []points.Target `json:"targets"`
		}
		if err := c.ShouldBindJSON(&req); err != nil {
			fail(c, http.StatusBadRequest, errors.New("积分估算请求格式无效"))
			return
		}
		result, err := service.Estimate(req.Targets)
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

func pointRateAdmin(c *gin.Context, owners workspaceOwners) (*model.User, bool) {
	if principal, ok := hostedSystemConfig(c.Request); ok && principal.permission == "points" {
		return &model.User{ID: principal.accountID}, true
	}
	return localWorkspaceAdmin(c, owners, "积分定价仅限本地管理员管理")
}

func localWorkspaceAdmin(c *gin.Context, owners workspaceOwners, message string) (*model.User, bool) {
	if !isLoopbackRequest(c.Request) || strings.TrimSpace(c.GetHeader("X-Beeftv-Client")) != "" {
		fail(c, http.StatusForbidden, errors.New(message))
		return nil, false
	}
	if _, external := externalBusiness(c); external {
		fail(c, http.StatusForbidden, errors.New(message))
		return nil, false
	}
	if dependencies, exists := runtimeDependencies(c); exists && dependencies.DesktopTrust != nil && !trustedDesktopUI(c) {
		fail(c, http.StatusForbidden, errors.New(message))
		return nil, false
	}
	user, err := currentUser(c, owners)
	if err != nil {
		failService(c, err)
		return nil, false
	}
	if user.Role != model.UserRoleAdmin {
		fail(c, http.StatusForbidden, errors.New(message))
		return nil, false
	}
	return user, true
}

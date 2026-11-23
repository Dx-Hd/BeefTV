package operations

import (
	"strconv"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/pricing"
)

type CatalogCostEstimate struct {
	Items   []pricing.Estimate `json:"items"`
	Summary pricing.Summary    `json:"summary"`
}

func EstimatePublishedCatalogCost(domain Domain, targets []EstimateTarget) CatalogCostEstimate {
	var catalog *modelcatalog.CatalogResponse
	if reader, ok := domain.(ModelCatalogReader); ok {
		catalog, _ = reader.AgentModelCatalog()
	}
	items := make([]pricing.Estimate, 0, len(targets))
	for _, target := range targets {
		items = append(items, estimatePublishedTarget(catalog, target))
	}
	return CatalogCostEstimate{Items: items, Summary: pricing.Summarize(items)}
}

func estimatePublishedTarget(catalog *modelcatalog.CatalogResponse, target EstimateTarget) pricing.Estimate {
	channelID, model, ok := findEstimateModel(catalog, target.ModelKey)
	if !ok {
		return pricing.Unknown("找不到这个模型，暂无渠道公示价格")
	}
	table := model.Pricing
	if table == nil && target.Kind == "video" {
		table = pricing.FromVideoQuote(model.VideoPricing)
	}
	if table == nil {
		if channelID != beeftv.ChannelID {
			return pricing.Unknown("自带 Key 的渠道暂无公示价格")
		}
		return pricing.Unknown("这个模型暂无公示价格")
	}
	params := target.Parameters
	count, _ := strconv.Atoi(strings.TrimSpace(params["count"]))
	request := pricing.Target{Kind: target.Kind, Count: count, ReferenceImages: target.ReferenceImages, ReferenceVideos: target.ReferenceVideos}
	capability := estimateCapability(model.CapabilityConfig)
	switch target.Kind {
	case "image":
		var image *modelcatalog.ImageCapabilityConfig
		if capability != nil {
			image = capability.Image
		}
		request.Size, request.Quality = generation.ManagedImageSizeAndQuality(image, params["size"], params["quality"])
		request.Layers = params["seedreamMode"] == "layers"
		if outputs := generation.SequentialMaxImages(params["seedreamMaxImages"], target.ReferenceImages); outputs > 1 && (image == nil || image.SequentialGeneration.Supported) {
			request.Count = outputs
		}
	case "video":
		resolution, seconds := params["vquality"], params["seconds"]
		if capability != nil && capability.Video != nil {
			if strings.TrimSpace(resolution) == "" {
				resolution = capability.Video.DefaultResolution
			}
			if strings.TrimSpace(seconds) == "" && capability.Video.Duration.Default > 0 {
				seconds = strconv.Itoa(capability.Video.Duration.Default)
			}
		}
		request.Resolution = resolution
		request.Seconds, _ = strconv.ParseFloat(strings.TrimSpace(seconds), 64)
	case "audio":
		request.Characters = utf8.RuneCountInString(strings.TrimSpace(target.Text))
	}
	return pricing.Quote(table, request)
}

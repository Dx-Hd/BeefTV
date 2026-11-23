package operations

import (
	"encoding/json"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
)

type EstimateTarget struct {
	ModelKey        string            `json:"modelKey"`
	Kind            string            `json:"kind"`
	Parameters      map[string]string `json:"parameters,omitempty"`
	ReferenceImages int               `json:"referenceImages,omitempty"`
	ReferenceVideos int               `json:"referenceVideos,omitempty"`
	ReferenceAudios int               `json:"referenceAudios,omitempty"`
	Text            string            `json:"text,omitempty"`
}

type GenerationEstimate = points.Result

type GenerationPointEstimator interface {
	Estimate([]points.Target) (points.Result, error)
}

const maxEstimateTargets = 2000

func registerGenerationEstimateOp(r *Registry) {
	r.Register(Op{ID: "generation.estimate", Summary: "按积分配置预估一组生成的积分；不联网、不写入、不建任务", ReadOnly: true, Scope: ScopeWorkspaceRead,
		Params: json.RawMessage(`{"type":"object","properties":{"targets":{"type":"array","minItems":1,"maxItems":2000,"items":{"type":"object","properties":{"modelKey":{"type":"string"},"kind":{"type":"string","enum":["image","video","audio"]},"parameters":{"type":"object","additionalProperties":{"type":"string"},"description":"与节点相同的生成参数，如 size、quality、count、vquality、seconds"},"referenceImages":{"type":"integer","minimum":0},"referenceVideos":{"type":"integer","minimum":0},"referenceAudios":{"type":"integer","minimum":0},"text":{"type":"string","description":"配音台词"}},"required":["modelKey","kind"]}}},"required":["targets"]}`),
		Handler: func(ctx *Context, raw json.RawMessage) (any, error) {
			var args struct {
				Targets []EstimateTarget `json:"targets"`
			}
			if err := decodeParams(raw, &args); err != nil {
				return nil, err
			}
			if len(args.Targets) == 0 || len(args.Targets) > maxEstimateTargets {
				return nil, InvalidArg("invalid_batch", "targets 必须是 1..2000 项的数组")
			}
			for _, target := range args.Targets {
				if target.Kind != "image" && target.Kind != "video" && target.Kind != "audio" {
					return nil, InvalidArg("invalid_kind", "kind 只能是 image、video 或 audio")
				}
				if target.ReferenceImages < 0 || target.ReferenceVideos < 0 || target.ReferenceAudios < 0 {
					return nil, InvalidArg("invalid_params", "参考素材数量不能为负数")
				}
			}
			return EstimateGenerationCost(ctx.Domain, ctx.Points, args.Targets), nil
		}})
}

func EstimateGenerationCost(domain Domain, estimator GenerationPointEstimator, targets []EstimateTarget) GenerationEstimate {
	var catalog *modelcatalog.CatalogResponse
	if reader, ok := domain.(ModelCatalogReader); ok {
		catalog, _ = reader.AgentModelCatalog()
	}
	items := make([]points.Target, 0, len(targets))
	for _, target := range targets {
		params := make(map[string]string, len(target.Parameters))
		for key, value := range target.Parameters {
			params[key] = value
		}
		if target.Kind == "video" {
			_, model, found := findEstimateModel(catalog, target.ModelKey)
			if found {
				capability := estimateCapability(model.CapabilityConfig)
				if capability != nil && capability.Video != nil {
					if strings.TrimSpace(params["size"]) == "" {
						params["size"] = capability.Video.DefaultRatio
					}
					if strings.TrimSpace(params["vquality"]) == "" {
						params["vquality"] = capability.Video.DefaultResolution
					}
					if strings.TrimSpace(params["seconds"]) == "" && capability.Video.Duration.Default > 0 {
						params["seconds"] = strconv.Itoa(capability.Video.Duration.Default)
					}
				}
			}
		}
		items = append(items, points.Target{ModelKey: target.ModelKey, Kind: target.Kind, Text: target.Text, Parameters: params, ReferenceImages: target.ReferenceImages, ReferenceVideos: target.ReferenceVideos, ReferenceAudios: target.ReferenceAudios})
	}
	if estimator != nil {
		result, err := estimator.Estimate(items)
		if err == nil && len(result.Items) == len(items) {
			return result
		}
	}
	result := GenerationEstimate{Items: make([]points.Estimate, len(items))}
	for i := range result.Items {
		result.Items[i] = points.Estimate{Label: "积分暂不可用", Basis: "无法读取积分配置", Text: "积分暂不可用，请稍后重试"}
	}
	result.Summary.Unknown = len(items)
	result.Summary.Text = "积分暂不可用，请稍后重试"
	return result
}

func findEstimateModel(catalog *modelcatalog.CatalogResponse, modelKey string) (string, modelcatalog.PublicChannelModel, bool) {
	if catalog == nil {
		return "", modelcatalog.PublicChannelModel{}, false
	}
	channelID, shortKey := "", strings.TrimSpace(modelKey)
	if i := strings.Index(shortKey, "::"); i >= 0 {
		channelID, shortKey = strings.TrimSpace(shortKey[:i]), strings.TrimSpace(shortKey[i+2:])
	}
	if shortKey == "" {
		return "", modelcatalog.PublicChannelModel{}, false
	}
	for _, channel := range catalog.Channels {
		if channelID != "" && channel.ID != channelID {
			continue
		}
		for _, model := range channel.Models {
			if model.ModelKey == shortKey || model.ID == shortKey {
				return channel.ID, model, true
			}
		}
	}
	return "", modelcatalog.PublicChannelModel{}, false
}

func estimateCapability(config map[string]any) *modelcatalog.ModelCapabilityConfig {
	if len(config) == 0 {
		return nil
	}
	raw, err := json.Marshal(config)
	if err != nil {
		return nil
	}
	value, err := modelcatalog.DecodeModelCapabilityConfig(string(raw))
	if err != nil {
		return nil
	}
	return value
}

type estimatedGenerationTarget struct {
	GenerationTarget
	Estimate points.Estimate `json:"estimate"`
}

func estimateGenerationTargets(nodes map[string]map[string]any, targets []GenerationTarget) []EstimateTarget {
	result := make([]EstimateTarget, 0, len(targets))
	for _, target := range targets {
		item := EstimateTarget{ModelKey: target.ModelKey, Kind: target.Kind, Parameters: target.Parameters}
		for _, id := range target.ReferenceNodeIDs {
			switch nodeGenerationKind(nodes[id]) {
			case "video":
				item.ReferenceVideos++
			case "audio":
				item.ReferenceAudios++
			default:
				item.ReferenceImages++
			}
		}
		if target.Kind == "audio" {
			item.Text = target.Prompt
		}
		result = append(result, item)
	}
	return result
}

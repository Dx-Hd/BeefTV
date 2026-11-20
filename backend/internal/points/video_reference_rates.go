package points

import (
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/model"
)

const MaxVideoReferences = 50

type VideoReferenceRate struct {
	FrameRoles      string `json:"frameRoles,omitempty"`
	Operation       string `json:"operation,omitempty"`
	ReferenceImages int    `json:"referenceImages"`
	ReferenceVideos int    `json:"referenceVideos"`
	ReferenceAudios int    `json:"referenceAudios"`
	GenerateAudio   bool   `json:"generateAudio"`
	PointsPerSecond int64  `json:"pointsPerSecond"`
	APICostMicros   int64  `json:"apiCostMicros"`
}

type PublicVideoReferenceRate struct {
	FrameRoles      string `json:"frameRoles,omitempty"`
	Operation       string `json:"operation,omitempty"`
	ReferenceImages int    `json:"referenceImages"`
	ReferenceVideos int    `json:"referenceVideos"`
	ReferenceAudios int    `json:"referenceAudios"`
	GenerateAudio   bool   `json:"generateAudio"`
	PointsPerSecond int64  `json:"pointsPerSecond"`
}

func validVideoFrameRate(roles, operation string, imageCount int) bool {
	if roles == "" {
		return operation == "" || operation == "reference_to_video"
	}
	if !model.ValidVideoFrameRoles(roles) {
		return false
	}
	return (operation == "image_to_video" || operation == "reference_to_video") && imageCount >= strings.Count(roles, ",")+1
}

func validateVideoReferenceRates(items []VideoReferenceRate) error {
	if len(items) > 128 {
		return fmt.Errorf("%w：每条视频定价最多配置 128 种参考组合", ErrInvalid)
	}
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		if !ValidVideoReferenceCounts(item.ReferenceImages, item.ReferenceVideos, item.ReferenceAudios) || item.ReferenceImages+item.ReferenceVideos+item.ReferenceAudios == 0 {
			return fmt.Errorf("%w：参考图片、视频和音频合计需为 1 至 %d 份", ErrInvalid, MaxVideoReferences)
		}
		if !validVideoFrameRate(item.FrameRoles, item.Operation, item.ReferenceImages) {
			return fmt.Errorf("%w：关键帧组合、视频操作或图片数量无效", ErrInvalid)
		}
		if item.PointsPerSecond < 0 || item.PointsPerSecond > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 {
			return fmt.Errorf("%w：参考组合的每秒积分和 API 成本必须是有效的非负数", ErrInvalid)
		}
		key := fmt.Sprintf("%s:%s:%d:%d:%d:%t", item.FrameRoles, item.Operation, item.ReferenceImages, item.ReferenceVideos, item.ReferenceAudios, item.GenerateAudio)
		if seen[key] {
			return fmt.Errorf("%w：关键帧、操作、参考素材数量和声音相同的组合不能重复设置", ErrInvalid)
		}
		seen[key] = true
	}
	return nil
}

func ValidVideoReferenceCounts(images, videos, audios int) bool {
	return images >= 0 && videos >= 0 && audios >= 0 && images <= MaxVideoReferences && videos <= MaxVideoReferences && audios <= MaxVideoReferences && images+videos+audios <= MaxVideoReferences
}

func videoRateForReferences(rate Rate, target Target) (Rate, error) {
	if !ValidVideoReferenceCounts(target.ReferenceImages, target.ReferenceVideos, target.ReferenceAudios) {
		return Rate{}, ErrInvalid
	}
	frameRoles, operation := target.Parameters["videoFrameRoles"], target.Parameters["videoFrameOperation"]
	if !validVideoFrameRate(frameRoles, operation, target.ReferenceImages) {
		return Rate{}, ErrInvalid
	}
	for _, item := range rate.ReferenceRates {
		if item.FrameRoles == frameRoles && item.Operation == operation && item.ReferenceImages == target.ReferenceImages && item.ReferenceVideos == target.ReferenceVideos && item.ReferenceAudios == target.ReferenceAudios && item.GenerateAudio == (target.Parameters["generateAudio"] == "true") {
			rate.PointsPerSecond, rate.APICostMicros = item.PointsPerSecond, item.APICostMicros
			rate.AllowGenerateAudio = item.GenerateAudio
			rate.AllowImageReferences, rate.AllowVideoReferences, rate.AllowAudioReferences = item.ReferenceImages > 0, item.ReferenceVideos > 0, item.ReferenceAudios > 0
			return rate, nil
		}
	}
	// Video cost depends only on duration; an unmatched reference tier uses the base per-second rate.
	return rate, nil
}

func publicVideoReferenceRates(items []VideoReferenceRate) []PublicVideoReferenceRate {
	result := make([]PublicVideoReferenceRate, 0, len(items))
	for _, item := range items {
		result = append(result, PublicVideoReferenceRate{FrameRoles: item.FrameRoles, Operation: item.Operation, ReferenceImages: item.ReferenceImages, ReferenceVideos: item.ReferenceVideos, ReferenceAudios: item.ReferenceAudios, GenerateAudio: item.GenerateAudio, PointsPerSecond: item.PointsPerSecond})
	}
	return result
}

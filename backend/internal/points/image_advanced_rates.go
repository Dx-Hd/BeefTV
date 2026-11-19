package points

import "fmt"

type ImageAdvancedRate struct {
	ReferenceImages       int   `json:"referenceImages"`
	HasMask               bool  `json:"hasMask"`
	TransparentBackground bool  `json:"transparentBackground"`
	PointsPerImage        int64 `json:"pointsPerImage"`
	APICostMicros         int64 `json:"apiCostMicros"`
}

type PublicImageAdvancedRate struct {
	ReferenceImages       int   `json:"referenceImages"`
	HasMask               bool  `json:"hasMask"`
	TransparentBackground bool  `json:"transparentBackground"`
	PointsPerImage        int64 `json:"pointsPerImage"`
}

func validateImageAdvancedRates(items []ImageAdvancedRate) error {
	if len(items) > 64 {
		return ErrInvalid
	}
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		if item.ReferenceImages < 0 || item.ReferenceImages > 16 || (!item.HasMask && !item.TransparentBackground) || (item.HasMask && item.ReferenceImages == 0) || item.PointsPerImage < 0 || item.PointsPerImage > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 {
			return fmt.Errorf("%w：请明确填写参考图数量、蒙版或透明背景以及积分和 API 成本；蒙版编辑至少需要一张源图片", ErrInvalid)
		}
		key := fmt.Sprintf("%d:%t:%t", item.ReferenceImages, item.HasMask, item.TransparentBackground)
		if seen[key] {
			return fmt.Errorf("%w：相同的参考图数量、蒙版与透明背景组合不能重复定价", ErrInvalid)
		}
		seen[key] = true
	}
	return nil
}

func advancedImagePrice(rate ImageRate, target Target) (int64, int64, error) {
	for _, item := range rate.AdvancedRates {
		if item.ReferenceImages == target.ReferenceImages && item.HasMask == target.HasMask && item.TransparentBackground == (target.Parameters["transparentBackground"] == "true") {
			return item.PointsPerImage, item.APICostMicros, nil
		}
	}
	return 0, 0, ErrInvalid
}

func publicImageAdvancedRates(items []ImageAdvancedRate) []PublicImageAdvancedRate {
	result := make([]PublicImageAdvancedRate, 0, len(items))
	for _, item := range items {
		result = append(result, PublicImageAdvancedRate{ReferenceImages: item.ReferenceImages, HasMask: item.HasMask, TransparentBackground: item.TransparentBackground, PointsPerImage: item.PointsPerImage})
	}
	return result
}

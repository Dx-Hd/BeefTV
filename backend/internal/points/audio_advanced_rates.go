package points

import (
	"fmt"
	"strings"
)

type AudioAdvancedRate struct {
	AudioSpeed               string `json:"audioSpeed"`
	AudioPitch               string `json:"audioPitch"`
	AudioVolume              string `json:"audioVolume"`
	ReferenceAudios          int    `json:"referenceAudios"`
	SamePrice                bool   `json:"samePrice"`
	PointsPerThousand        int64  `json:"pointsPerThousand"`
	APICostMicrosPerThousand int64  `json:"apiCostMicrosPerThousand"`
}

type PublicAudioAdvancedRate struct {
	AudioSpeed        string `json:"audioSpeed"`
	AudioPitch        string `json:"audioPitch"`
	AudioVolume       string `json:"audioVolume"`
	ReferenceAudios   int    `json:"referenceAudios"`
	PointsPerThousand int64  `json:"pointsPerThousand"`
}

func normalizeAudioNumber(value string, positive bool) (string, error) {
	value = strings.TrimSpace(value)
	if value == "" || len(value) > 24 {
		return "", ErrInvalid
	}
	negative := strings.HasPrefix(value, "-")
	if negative {
		value = value[1:]
	}
	parts := strings.Split(value, ".")
	if len(parts) > 2 || parts[0] == "" || (len(parts) == 2 && parts[1] == "") {
		return "", ErrInvalid
	}
	for _, part := range parts {
		for _, ch := range part {
			if ch < '0' || ch > '9' {
				return "", ErrInvalid
			}
		}
	}
	integer := strings.TrimLeft(parts[0], "0")
	if integer == "" {
		integer = "0"
	}
	fraction := ""
	if len(parts) == 2 {
		fraction = strings.TrimRight(parts[1], "0")
	}
	if integer == "0" && fraction == "" {
		if positive {
			return "", ErrInvalid
		}
		return "0", nil
	}
	if negative {
		if positive {
			return "", ErrInvalid
		}
		integer = "-" + integer
	}
	if fraction != "" {
		integer += "." + fraction
	}
	return integer, nil
}

func audioParameters(params map[string]string) (string, string, string, error) {
	values := []string{params["audioSpeed"], params["audioPitch"], params["audioVolume"]}
	defaults := []string{"1", "0", "1"}
	for i := range values {
		if values[i] == "" {
			values[i] = defaults[i]
		}
		value, err := normalizeAudioNumber(values[i], i == 0)
		if err != nil || (i == 2 && strings.HasPrefix(value, "-")) {
			return "", "", "", ErrInvalid
		}
		values[i] = value
	}
	return values[0], values[1], values[2], nil
}

func normalizeAudioAdvancedRates(items []AudioAdvancedRate) error {
	if len(items) > 128 {
		return ErrInvalid
	}
	seen := make(map[string]bool, len(items))
	for i := range items {
		item := &items[i]
		if item.AudioSpeed == "" || item.AudioPitch == "" || item.AudioVolume == "" {
			return fmt.Errorf("%w：请完整填写配音参数组合", ErrInvalid)
		}
		speed, pitch, volume, err := audioParameters(map[string]string{"audioSpeed": item.AudioSpeed, "audioPitch": item.AudioPitch, "audioVolume": item.AudioVolume})
		if err != nil || item.ReferenceAudios < 0 || item.ReferenceAudios > 16 || (speed == "1" && pitch == "0" && volume == "1" && item.ReferenceAudios == 0) || item.PointsPerThousand < 0 || item.PointsPerThousand > 10000000 || item.APICostMicrosPerThousand < 0 || item.APICostMicrosPerThousand > 1000000000000 {
			return fmt.Errorf("%w：配音参数组合或价格无效", ErrInvalid)
		}
		item.AudioSpeed, item.AudioPitch, item.AudioVolume = speed, pitch, volume
		if item.SamePrice {
			item.PointsPerThousand, item.APICostMicrosPerThousand = 0, 0
		}
		key := fmt.Sprintf("%s:%s:%s:%d", speed, pitch, volume, item.ReferenceAudios)
		if seen[key] {
			return fmt.Errorf("%w：配音参数组合不能重复设置", ErrInvalid)
		}
		seen[key] = true
	}
	return nil
}

func audioAdvancedPrice(rate AudioRate, speed, pitch, volume string, references int) (int64, int64, error) {
	if speed == "1" && pitch == "0" && volume == "1" && references == 0 {
		return rate.PointsPerThousand, rate.APICostMicrosPerThousand, nil
	}
	for _, item := range rate.AdvancedRates {
		if item.AudioSpeed == speed && item.AudioPitch == pitch && item.AudioVolume == volume && item.ReferenceAudios == references {
			if item.SamePrice {
				return rate.PointsPerThousand, rate.APICostMicrosPerThousand, nil
			}
			return item.PointsPerThousand, item.APICostMicrosPerThousand, nil
		}
	}
	return 0, 0, ErrInvalid
}

func publicAudioAdvancedRates(rate AudioRate) []PublicAudioAdvancedRate {
	result := make([]PublicAudioAdvancedRate, 0, len(rate.AdvancedRates))
	for _, item := range rate.AdvancedRates {
		points := item.PointsPerThousand
		if item.SamePrice {
			points = rate.PointsPerThousand
		}
		result = append(result, PublicAudioAdvancedRate{AudioSpeed: item.AudioSpeed, AudioPitch: item.AudioPitch, AudioVolume: item.AudioVolume, ReferenceAudios: item.ReferenceAudios, PointsPerThousand: points})
	}
	return result
}

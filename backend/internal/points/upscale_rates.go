package points

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/topaz"

	"gorm.io/gorm"
)

const upscaleSettingKey = "generation_upscale_point_rates"

var ErrUpscaleRateNotConfigured = errors.New("该超分参数尚未配置团队积分定价")

type UpscaleRate struct {
	MediaType       string `json:"mediaType"`
	Mode            string `json:"mode"`
	Model           string `json:"model"`
	Scale           int    `json:"scale"`
	OutputFormat    string `json:"outputFormat"`
	MaxSourcePixels int64  `json:"maxSourcePixels"`
	PointsPerUnit   int64  `json:"pointsPerUnit"`
	APICostMicros   int64  `json:"apiCostMicros"`
}

type UpscaleRates struct {
	Revision int64         `json:"revision"`
	Items    []UpscaleRate `json:"items"`
}

type UpscaleTarget struct {
	MediaType    string `json:"mediaType"`
	Mode         string `json:"mode"`
	Model        string `json:"model"`
	Scale        int    `json:"scale"`
	OutputFormat string `json:"outputFormat"`
	SourceWidth  int64  `json:"sourceWidth"`
	SourceHeight int64  `json:"sourceHeight"`
	DurationMs   int64  `json:"durationMs,omitempty"`
}

type UpscaleQuote struct {
	RateRevision    int64  `json:"rateRevision"`
	MediaType       string `json:"mediaType"`
	Mode            string `json:"mode"`
	Model           string `json:"model"`
	Scale           int    `json:"scale"`
	OutputFormat    string `json:"outputFormat"`
	SourceWidth     int64  `json:"sourceWidth"`
	SourceHeight    int64  `json:"sourceHeight"`
	DurationMs      int64  `json:"durationMs,omitempty"`
	MaxSourcePixels int64  `json:"maxSourcePixels"`
	PointsPerUnit   int64  `json:"pointsPerUnit"`
	Points          int64  `json:"points"`
	APICostMicros   int64  `json:"-"`
	APICostPerUnit  int64  `json:"-"`
}

func cleanUpscaleRates(items []UpscaleRate) ([]UpscaleRate, error) {
	if len(items) > 1000 {
		return nil, ErrInvalid
	}
	clean := make([]UpscaleRate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.MediaType = strings.TrimSpace(item.MediaType)
		item.Mode = strings.TrimSpace(item.Mode)
		item.Model = strings.TrimSpace(item.Model)
		item.OutputFormat = strings.ToLower(strings.TrimSpace(item.OutputFormat))
		request := topaz.Request{ResourceID: "verified", ChannelID: "beeftv", Mode: item.Mode, Model: item.Model, Scale: float64(item.Scale), OutputFormat: item.OutputFormat}
		if item.OutputFormat == "" || topaz.Validate(request, item.MediaType) != nil || item.MaxSourcePixels <= 0 || item.MaxSourcePixels > 32768*32768 || item.PointsPerUnit < 0 || item.PointsPerUnit > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 {
			return nil, fmt.Errorf("%w：超分模型、倍率、格式、像素档位或积分无效", ErrInvalid)
		}
		key := fmt.Sprintf("%s\x00%s\x00%s\x00%d\x00%s\x00%d", item.MediaType, item.Mode, item.Model, item.Scale, item.OutputFormat, item.MaxSourcePixels)
		if seen[key] {
			return nil, fmt.Errorf("%w：同一超分参数和像素档位不能重复设置", ErrInvalid)
		}
		seen[key] = true
		clean = append(clean, item)
	}
	return clean, nil
}

func decodeUpscaleRates(raw string) (UpscaleRates, error) {
	var rates UpscaleRates
	if err := json.Unmarshal([]byte(raw), &rates); err != nil {
		return UpscaleRates{}, err
	}
	if rates.Revision < 1 || rates.Items == nil {
		return UpscaleRates{}, ErrInvalid
	}
	items, err := cleanUpscaleRates(rates.Items)
	if err != nil {
		return UpscaleRates{}, err
	}
	rates.Items = items
	return rates, nil
}

func (s *Service) LoadUpscaleRates() (UpscaleRates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", upscaleSettingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return UpscaleRates{Items: []UpscaleRate{}}, nil
	}
	if err != nil {
		return UpscaleRates{}, err
	}
	return decodeUpscaleRates(row.ValueJSON)
}

func (s *Service) SaveUpscaleRates(expectedRevision int64, items []UpscaleRate, actorID string) (UpscaleRates, error) {
	if expectedRevision < 0 || expectedRevision == math.MaxInt64 || items == nil {
		return UpscaleRates{}, ErrInvalid
	}
	clean, err := cleanUpscaleRates(items)
	if err != nil {
		return UpscaleRates{}, err
	}
	result := UpscaleRates{Revision: expectedRevision + 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return UpscaleRates{}, err
	}
	err = s.saveVersionedRates(upscaleSettingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		previous, err := decodeUpscaleRates(raw)
		return previous.Revision, err
	})
	if err != nil {
		return UpscaleRates{}, err
	}
	return result, nil
}

func (s *Service) QuoteUpscale(target UpscaleTarget) (UpscaleQuote, error) {
	target.MediaType = strings.TrimSpace(target.MediaType)
	target.Mode = strings.TrimSpace(target.Mode)
	target.Model = strings.TrimSpace(target.Model)
	target.OutputFormat = strings.ToLower(strings.TrimSpace(target.OutputFormat))
	request := topaz.Request{ResourceID: "verified", ChannelID: "beeftv", Mode: target.Mode, Model: target.Model, Scale: float64(target.Scale), OutputFormat: target.OutputFormat}
	if target.OutputFormat == "" || topaz.Validate(request, target.MediaType) != nil || target.SourceWidth <= 0 || target.SourceWidth > 32768 || target.SourceHeight <= 0 || target.SourceHeight > 32768 || (target.MediaType == "image" && target.DurationMs != 0) || (target.MediaType == "video" && (target.DurationMs <= 0 || target.DurationMs > 300000)) {
		return UpscaleQuote{}, fmt.Errorf("%w：超分素材或参数无效", ErrInvalid)
	}
	rates, err := s.LoadUpscaleRates()
	if err != nil {
		return UpscaleQuote{}, err
	}
	pixels := target.SourceWidth * target.SourceHeight
	var selected *UpscaleRate
	for i := range rates.Items {
		rate := &rates.Items[i]
		if rate.MediaType == target.MediaType && rate.Mode == target.Mode && rate.Model == target.Model && rate.Scale == target.Scale && rate.OutputFormat == target.OutputFormat && rate.MaxSourcePixels >= pixels && (selected == nil || rate.MaxSourcePixels < selected.MaxSourcePixels) {
			selected = rate
		}
	}
	if selected == nil {
		return UpscaleQuote{}, ErrUpscaleRateNotConfigured
	}
	quote := UpscaleQuote{RateRevision: rates.Revision, MediaType: target.MediaType, Mode: target.Mode, Model: target.Model, Scale: target.Scale, OutputFormat: target.OutputFormat, SourceWidth: target.SourceWidth, SourceHeight: target.SourceHeight, DurationMs: target.DurationMs, MaxSourcePixels: selected.MaxSourcePixels, PointsPerUnit: selected.PointsPerUnit, APICostPerUnit: selected.APICostMicros}
	if target.MediaType == "image" {
		quote.Points, quote.APICostMicros = selected.PointsPerUnit, selected.APICostMicros
	} else {
		quote.Points = (selected.PointsPerUnit*target.DurationMs + 999) / 1000
		quote.APICostMicros = (selected.APICostMicros*target.DurationMs + 999) / 1000
	}
	return quote, nil
}

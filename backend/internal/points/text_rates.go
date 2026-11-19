package points

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

const textSettingKey = "generation_text_point_rates"

const MaxTextOutputTokens = 1000000

type TextRate struct {
	ModelKey        string `json:"modelKey"`
	PointsPerCall   int64  `json:"pointsPerCall"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
}

type TextRates struct {
	Revision int64      `json:"revision"`
	Items    []TextRate `json:"items"`
}

type TextQuote struct {
	RateRevision    int64  `json:"rateRevision"`
	ModelKey        string `json:"modelKey"`
	Kind            string `json:"kind"`
	Points          int64  `json:"points"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
}

func (s *Service) LoadTextRates() (TextRates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", textSettingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return TextRates{Items: []TextRate{}}, nil
	}
	if err != nil {
		return TextRates{}, err
	}
	return decodeTextRates(row.ValueJSON)
}

func decodeTextRates(raw string) (TextRates, error) {
	var result TextRates
	if err := json.Unmarshal([]byte(raw), &result); err != nil {
		return TextRates{}, err
	}
	if result.Revision < 0 || result.Revision > 9007199254740991 || len(result.Items) > 1000 {
		return TextRates{}, ErrInvalid
	}
	if result.Items == nil {
		result.Items = []TextRate{}
	}
	seen := make(map[string]bool, len(result.Items))
	for _, item := range result.Items {
		if !validTextRate(item) || seen[item.ModelKey] {
			return TextRates{}, ErrInvalid
		}
		seen[item.ModelKey] = true
	}
	return result, nil
}

func validTextRate(item TextRate) bool {
	parts := strings.SplitN(item.ModelKey, "::", 2)
	return item.ModelKey == strings.TrimSpace(item.ModelKey) && len(parts) == 2 && strings.TrimSpace(parts[0]) != "" && strings.TrimSpace(parts[1]) != "" && len(item.ModelKey) <= 240 && utf8.ValidString(item.ModelKey) && strings.IndexFunc(item.ModelKey, unicode.IsControl) < 0 && item.PointsPerCall >= 0 && item.PointsPerCall <= 10000000 && item.MaxOutputTokens >= 1 && item.MaxOutputTokens <= MaxTextOutputTokens
}

func (s *Service) SaveTextRates(expectedRevision int64, items []TextRate, actorID string) (TextRates, error) {
	if expectedRevision < 0 || expectedRevision >= 9007199254740991 || strings.TrimSpace(actorID) == "" || len(items) > 1000 {
		return TextRates{}, ErrInvalid
	}
	clean := make([]TextRate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.ModelKey = strings.TrimSpace(item.ModelKey)
		if !validTextRate(item) {
			return TextRates{}, fmt.Errorf("%w：请选择模型并填写有效的每次积分和输出上限", ErrInvalid)
		}
		if seen[item.ModelKey] {
			return TextRates{}, fmt.Errorf("%w：同一模型不能重复设置", ErrInvalid)
		}
		seen[item.ModelKey] = true
		clean = append(clean, item)
	}
	result := TextRates{Revision: expectedRevision + 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return TextRates{}, err
	}
	err = s.saveVersionedRates(textSettingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		previous, err := decodeTextRates(raw)
		return previous.Revision, err
	})
	return result, err
}

func (s *Service) QuoteText(modelKey string, maxOutputTokens int) (TextQuote, error) {
	modelKey = strings.TrimSpace(modelKey)
	if modelKey == "" || maxOutputTokens < 1 {
		return TextQuote{}, ErrInvalid
	}
	rates, err := s.LoadTextRates()
	if err != nil {
		return TextQuote{}, err
	}
	for _, rate := range rates.Items {
		if rate.ModelKey == modelKey && maxOutputTokens <= rate.MaxOutputTokens {
			return TextQuote{RateRevision: rates.Revision, ModelKey: modelKey, Kind: "text", Points: rate.PointsPerCall, MaxOutputTokens: maxOutputTokens}, nil
		}
	}
	return TextQuote{}, ErrInvalid
}

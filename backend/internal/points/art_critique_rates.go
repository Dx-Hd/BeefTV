package points

import (
	"encoding/json"
	"errors"
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

const artCritiqueSettingKey = "generation_art_critique_point_rates"

var ErrArtCritiqueRateNotConfigured = errors.New("该审美批改阶段或参数尚未配置团队多模态积分定价")

var artCritiqueStages = map[string]bool{
	"analyze_art_scene":          true,
	"review_art_composition":     true,
	"review_art_color":           true,
	"review_art_lighting":        true,
	"review_art_structure":       true,
	"aggregate_art_critique":     true,
	"ground_art_critique_issues": true,
	"verify_art_critique":        true,
	"generate_art_edit_prompts":  true,
}

type ArtCritiqueRate struct {
	ModelKey        string `json:"modelKey"`
	Stage           string `json:"stage"`
	PointsPerCall   int64  `json:"pointsPerCall"`
	APICostMicros   int64  `json:"apiCostMicros"`
	MaxOutputTokens int    `json:"maxOutputTokens"`
	MaxRequestBytes int    `json:"maxRequestBytes"`
	MaxImageBytes   int64  `json:"maxImageBytes"`
	MaxImagePixels  int64  `json:"maxImagePixels"`
}

type ArtCritiqueRates struct {
	Revision int64             `json:"revision"`
	Items    []ArtCritiqueRate `json:"items"`
}

type ArtCritiqueQuote struct {
	RateRevision  int64  `json:"rateRevision"`
	ModelKey      string `json:"modelKey"`
	Stage         string `json:"stage"`
	Points        int64  `json:"points"`
	APICostMicros int64  `json:"-"`
}

func cleanArtCritiqueRates(items []ArtCritiqueRate) ([]ArtCritiqueRate, error) {
	if items == nil || len(items) > 1000 {
		return nil, ErrInvalid
	}
	result := make([]ArtCritiqueRate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.ModelKey = strings.TrimSpace(item.ModelKey)
		key := item.ModelKey + "\x00" + item.Stage
		if !validTextRate(TextRate{ModelKey: item.ModelKey, MaxOutputTokens: 1}) || !artCritiqueStages[item.Stage] ||
			item.PointsPerCall < 0 || item.PointsPerCall > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 ||
			item.MaxOutputTokens < 1 || item.MaxOutputTokens > MaxTextOutputTokens || item.MaxRequestBytes < 1 || item.MaxRequestBytes > 1<<20 ||
			item.MaxImageBytes < 1 || item.MaxImageBytes > 64<<20 || item.MaxImagePixels < 1 || item.MaxImagePixels > 32768*32768 || seen[key] {
			return nil, fmt.Errorf("%w：审美批改模型、阶段、积分、成本或请求上限无效", ErrInvalid)
		}
		seen[key] = true
		result = append(result, item)
	}
	return result, nil
}

func decodeArtCritiqueRates(raw string) (ArtCritiqueRates, error) {
	var stored struct {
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
	if json.Unmarshal([]byte(raw), &stored) != nil || stored.Revision == nil || *stored.Revision < 1 || *stored.Revision > 9007199254740991 || stored.Items == nil {
		return ArtCritiqueRates{}, ErrInvalid
	}
	items := make([]ArtCritiqueRate, 0, len(stored.Items))
	for _, item := range stored.Items {
		if item.PointsPerCall == nil || item.APICostMicros == nil || item.MaxOutputTokens == nil || item.MaxRequestBytes == nil || item.MaxImageBytes == nil || item.MaxImagePixels == nil {
			return ArtCritiqueRates{}, ErrInvalid
		}
		items = append(items, ArtCritiqueRate{ModelKey: item.ModelKey, Stage: item.Stage, PointsPerCall: *item.PointsPerCall, APICostMicros: *item.APICostMicros, MaxOutputTokens: *item.MaxOutputTokens, MaxRequestBytes: *item.MaxRequestBytes, MaxImageBytes: *item.MaxImageBytes, MaxImagePixels: *item.MaxImagePixels})
	}
	items, err := cleanArtCritiqueRates(items)
	if err != nil {
		return ArtCritiqueRates{}, err
	}
	return ArtCritiqueRates{Revision: *stored.Revision, Items: items}, nil
}

func (s *Service) LoadArtCritiqueRates() (ArtCritiqueRates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", artCritiqueSettingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return ArtCritiqueRates{Items: []ArtCritiqueRate{}}, nil
	}
	if err != nil {
		return ArtCritiqueRates{}, err
	}
	return decodeArtCritiqueRates(row.ValueJSON)
}

func (s *Service) SaveArtCritiqueRates(expectedRevision int64, items []ArtCritiqueRate, actorID string) (ArtCritiqueRates, error) {
	if expectedRevision < 0 || expectedRevision >= 9007199254740991 || strings.TrimSpace(actorID) == "" {
		return ArtCritiqueRates{}, ErrInvalid
	}
	clean, err := cleanArtCritiqueRates(items)
	if err != nil {
		return ArtCritiqueRates{}, err
	}
	result := ArtCritiqueRates{Revision: expectedRevision + 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return ArtCritiqueRates{}, err
	}
	err = s.saveVersionedRates(artCritiqueSettingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		previous, err := decodeArtCritiqueRates(raw)
		return previous.Revision, err
	})
	if err != nil {
		return ArtCritiqueRates{}, err
	}
	return result, nil
}

func (s *Service) QuoteArtCritique(modelKey, stage string, requestBytes int, imageBytes, imagePixels int64, outputTokens int) (ArtCritiqueQuote, error) {
	if !validTextRate(TextRate{ModelKey: modelKey, MaxOutputTokens: 1}) || !artCritiqueStages[stage] || requestBytes < 1 || imageBytes < 1 || imagePixels < 1 || outputTokens < 1 {
		return ArtCritiqueQuote{}, ErrInvalid
	}
	rates, err := s.LoadArtCritiqueRates()
	if err != nil {
		return ArtCritiqueQuote{}, err
	}
	for _, rate := range rates.Items {
		if rate.ModelKey == modelKey && rate.Stage == stage && requestBytes <= rate.MaxRequestBytes && imageBytes <= rate.MaxImageBytes && imagePixels <= rate.MaxImagePixels && outputTokens <= rate.MaxOutputTokens {
			return ArtCritiqueQuote{RateRevision: rates.Revision, ModelKey: modelKey, Stage: stage, Points: rate.PointsPerCall, APICostMicros: rate.APICostMicros}, nil
		}
	}
	return ArtCritiqueQuote{}, ErrArtCritiqueRateNotConfigured
}

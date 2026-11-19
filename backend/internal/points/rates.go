package points

import (
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"regexp"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

const settingKey = "generation_point_rates"
const imageSettingKey = "generation_image_point_rates"
const audioSettingKey = "generation_audio_point_rates"

var (
	ErrConflict       = errors.New("积分定价已被修改，请重新加载")
	ErrInvalid        = errors.New("积分定价格式无效")
	resolutionPattern = regexp.MustCompile(`^[0-9]{3,4}p?$`)
	imageSizePattern  = regexp.MustCompile(`^[0-9]{2,5}x[0-9]{2,5}$`)
)

type Rate struct {
	ModelKey             string               `json:"modelKey"`
	Resolution           string               `json:"resolution"`
	PointsPerSecond      int64                `json:"pointsPerSecond"`
	APICostMicros        int64                `json:"apiCostMicros"`
	AllowPortrait        bool                 `json:"allowPortrait"`
	AllowGenerateAudio   bool                 `json:"allowGenerateAudio"`
	AllowImageReferences bool                 `json:"allowImageReferences"`
	AllowVideoReferences bool                 `json:"allowVideoReferences"`
	AllowAudioReferences bool                 `json:"allowAudioReferences"`
	ReferenceRates       []VideoReferenceRate `json:"referenceRates,omitempty"`
}

type Rates struct {
	Revision                int64  `json:"revision"`
	ReferencePricingVersion int    `json:"referencePricingVersion"`
	Items                   []Rate `json:"items"`
}

type ImageReferenceRate struct {
	ReferenceImages int   `json:"referenceImages"`
	PointsPerImage  int64 `json:"pointsPerImage"`
	APICostMicros   int64 `json:"apiCostMicros"`
}

type PublicImageReferenceRate struct {
	ReferenceImages int   `json:"referenceImages"`
	PointsPerImage  int64 `json:"pointsPerImage"`
}

type ImageRate struct {
	ModelKey            string               `json:"modelKey"`
	Size                string               `json:"size"`
	Quality             string               `json:"quality"`
	PointsPerImage      int64                `json:"pointsPerImage"`
	APICostMicros       int64                `json:"apiCostMicros"`
	AllowReferenceImage bool                 `json:"allowReferenceImage"`
	ReferenceRates      []ImageReferenceRate `json:"referenceRates,omitempty"`
	AdvancedRates       []ImageAdvancedRate  `json:"advancedRates,omitempty"`
}

type ImageRates struct {
	Revision                int64       `json:"revision"`
	ReferencePricingVersion int         `json:"referencePricingVersion"`
	AdvancedPricingVersion  int         `json:"advancedPricingVersion"`
	Items                   []ImageRate `json:"items"`
}

type PublicImageRate struct {
	ModelKey            string                     `json:"modelKey"`
	Size                string                     `json:"size"`
	Quality             string                     `json:"quality"`
	PointsPerImage      int64                      `json:"pointsPerImage"`
	AllowReferenceImage bool                       `json:"allowReferenceImage"`
	ReferenceRates      []PublicImageReferenceRate `json:"referenceRates,omitempty"`
	AdvancedRates       []PublicImageAdvancedRate  `json:"advancedRates,omitempty"`
}

type AudioRate struct {
	ModelKey                 string              `json:"modelKey"`
	Voice                    string              `json:"voice"`
	Format                   string              `json:"format"`
	PointsPerThousand        int64               `json:"pointsPerThousand"`
	APICostMicrosPerThousand int64               `json:"apiCostMicrosPerThousand"`
	AdvancedRates            []AudioAdvancedRate `json:"advancedRates,omitempty"`
}

type AudioRates struct {
	Revision               int64       `json:"revision"`
	AdvancedPricingVersion int         `json:"advancedPricingVersion"`
	Items                  []AudioRate `json:"items"`
}

type PublicAudioRate struct {
	ModelKey          string                    `json:"modelKey"`
	Voice             string                    `json:"voice"`
	Format            string                    `json:"format"`
	PointsPerThousand int64                     `json:"pointsPerThousand"`
	AdvancedRates     []PublicAudioAdvancedRate `json:"advancedRates,omitempty"`
}

type PublicRate struct {
	ModelKey             string                     `json:"modelKey"`
	Resolution           string                     `json:"resolution"`
	PointsPerSecond      int64                      `json:"pointsPerSecond"`
	AllowPortrait        bool                       `json:"allowPortrait"`
	AllowGenerateAudio   bool                       `json:"allowGenerateAudio"`
	AllowImageReferences bool                       `json:"allowImageReferences"`
	AllowVideoReferences bool                       `json:"allowVideoReferences"`
	AllowAudioReferences bool                       `json:"allowAudioReferences"`
	ReferenceRates       []PublicVideoReferenceRate `json:"referenceRates,omitempty"`
}

func (s *Service) PublicRates() ([]PublicRate, error) {
	rates, err := s.Load()
	if err != nil {
		return nil, err
	}
	items := make([]PublicRate, 0, len(rates.Items))
	for _, rate := range rates.Items {
		items = append(items, PublicRate{ModelKey: rate.ModelKey, Resolution: rate.Resolution, PointsPerSecond: rate.PointsPerSecond, AllowPortrait: rate.AllowPortrait, AllowGenerateAudio: rate.AllowGenerateAudio, AllowImageReferences: rate.AllowImageReferences, AllowVideoReferences: rate.AllowVideoReferences, AllowAudioReferences: rate.AllowAudioReferences, ReferenceRates: publicVideoReferenceRates(rate.ReferenceRates)})
	}
	return items, nil
}

type Service struct {
	db *gorm.DB
}

func New(db *gorm.DB) *Service { return &Service{db: db} }

func (s *Service) Load() (Rates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", settingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return Rates{ReferencePricingVersion: 1, Items: []Rate{}}, nil
	}
	if err != nil {
		return Rates{}, err
	}
	return decodeRates(row.ValueJSON)
}

func decodeRates(raw string) (Rates, error) {
	var value Rates
	if err := json.Unmarshal([]byte(raw), &value); err != nil {
		return Rates{}, err
	}
	if value.Items == nil {
		value.Items = []Rate{}
	}
	value.ReferencePricingVersion = 1
	return value, nil
}

func (s *Service) Save(expectedRevision int64, items []Rate, actorID string) (Rates, error) {
	if expectedRevision < 0 || len(items) > 1000 {
		return Rates{}, ErrInvalid
	}
	clean := make([]Rate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.ModelKey = strings.TrimSpace(item.ModelKey)
		item.Resolution = normalizeResolution(item.Resolution)
		parts := strings.SplitN(item.ModelKey, "::", 2)
		if len(parts) != 2 || strings.TrimSpace(parts[0]) == "" || strings.TrimSpace(parts[1]) == "" || len(item.ModelKey) > 240 || strings.IndexFunc(item.ModelKey, unicode.IsControl) >= 0 || !validResolution(item.Resolution) {
			return Rates{}, fmt.Errorf("%w：请选择渠道和模型，并填写有效的视频清晰度", ErrInvalid)
		}
		if item.PointsPerSecond < 0 || item.PointsPerSecond > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 {
			return Rates{}, fmt.Errorf("%w：积分和 API 成本必须是有效的非负数", ErrInvalid)
		}
		if err := validateVideoReferenceRates(item.ReferenceRates); err != nil {
			return Rates{}, err
		}
		key := item.ModelKey + "\x00" + item.Resolution
		if seen[key] {
			return Rates{}, fmt.Errorf("%w：同一渠道、模型和清晰度不能重复设置", ErrInvalid)
		}
		seen[key] = true
		clean = append(clean, item)
	}
	result := Rates{Revision: expectedRevision + 1, ReferencePricingVersion: 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return Rates{}, err
	}
	err = s.saveVersionedRates(settingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		previous, err := decodeRates(raw)
		return previous.Revision, err
	})
	return result, err
}

func (s *Service) LoadImageRates() (ImageRates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", imageSettingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return ImageRates{ReferencePricingVersion: 1, AdvancedPricingVersion: 1, Items: []ImageRate{}}, nil
	}
	if err != nil {
		return ImageRates{}, err
	}
	var value ImageRates
	if err := json.Unmarshal([]byte(row.ValueJSON), &value); err != nil {
		return ImageRates{}, err
	}
	if value.Items == nil {
		value.Items = []ImageRate{}
	}
	value.ReferencePricingVersion = 1
	value.AdvancedPricingVersion = 1
	return value, nil
}

func (s *Service) PublicImageRates() ([]PublicImageRate, error) {
	rates, err := s.LoadImageRates()
	if err != nil {
		return nil, err
	}
	result := make([]PublicImageRate, 0, len(rates.Items))
	for _, rate := range rates.Items {
		references := make([]PublicImageReferenceRate, 0, len(rate.ReferenceRates))
		for _, reference := range rate.ReferenceRates {
			references = append(references, PublicImageReferenceRate{ReferenceImages: reference.ReferenceImages, PointsPerImage: reference.PointsPerImage})
		}
		result = append(result, PublicImageRate{ModelKey: rate.ModelKey, Size: rate.Size, Quality: rate.Quality, PointsPerImage: rate.PointsPerImage, AllowReferenceImage: rate.AllowReferenceImage, ReferenceRates: references, AdvancedRates: publicImageAdvancedRates(rate.AdvancedRates)})
	}
	return result, nil
}

func (s *Service) SaveImageRates(expectedRevision int64, items []ImageRate, actorID string) (ImageRates, error) {
	if expectedRevision < 0 || len(items) > 1000 {
		return ImageRates{}, ErrInvalid
	}
	clean := make([]ImageRate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.ModelKey = strings.TrimSpace(item.ModelKey)
		item.Size = strings.ToLower(strings.TrimSpace(item.Size))
		item.Quality = strings.ToLower(strings.TrimSpace(item.Quality))
		parts := strings.SplitN(item.ModelKey, "::", 2)
		if len(parts) != 2 || strings.TrimSpace(parts[0]) == "" || strings.TrimSpace(parts[1]) == "" || len(item.ModelKey) > 240 || strings.IndexFunc(item.ModelKey, unicode.IsControl) >= 0 || !imageSizePattern.MatchString(item.Size) || !validResolution(item.Quality) || item.Quality == "auto" {
			return ImageRates{}, fmt.Errorf("%w：请选择模型并填写明确的图片尺寸与质量", ErrInvalid)
		}
		if item.PointsPerImage < 0 || item.PointsPerImage > 10000000 || item.APICostMicros < 0 || item.APICostMicros > 1000000000000 {
			return ImageRates{}, fmt.Errorf("%w：积分和 API 成本必须是有效的非负数", ErrInvalid)
		}
		if len(item.ReferenceRates) > 15 {
			return ImageRates{}, ErrInvalid
		}
		referenceCounts := map[int]bool{}
		for _, reference := range item.ReferenceRates {
			if reference.ReferenceImages < 2 || reference.ReferenceImages > 16 || referenceCounts[reference.ReferenceImages] || reference.PointsPerImage < 0 || reference.PointsPerImage > 10000000 || reference.APICostMicros < 0 || reference.APICostMicros > 1000000000000 {
				return ImageRates{}, fmt.Errorf("%w：多参考图定价需指定不同的参考图数量并填写有效积分和 API 成本", ErrInvalid)
			}
			referenceCounts[reference.ReferenceImages] = true
		}
		if err := validateImageAdvancedRates(item.AdvancedRates); err != nil {
			return ImageRates{}, err
		}
		key := item.ModelKey + "\x00" + item.Size + "\x00" + item.Quality
		if seen[key] {
			return ImageRates{}, fmt.Errorf("%w：同一模型、尺寸和质量不能重复设置", ErrInvalid)
		}
		seen[key] = true
		clean = append(clean, item)
	}
	result := ImageRates{Revision: expectedRevision + 1, ReferencePricingVersion: 1, AdvancedPricingVersion: 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return ImageRates{}, err
	}
	err = s.saveVersionedRates(imageSettingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		var previous ImageRates
		err := json.Unmarshal([]byte(raw), &previous)
		return previous.Revision, err
	})
	return result, err
}

func (s *Service) LoadAudioRates() (AudioRates, error) {
	var row model.SystemSetting
	err := s.db.First(&row, "key = ?", audioSettingKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return AudioRates{AdvancedPricingVersion: 1, Items: []AudioRate{}}, nil
	}
	if err != nil {
		return AudioRates{}, err
	}
	var value AudioRates
	if err := json.Unmarshal([]byte(row.ValueJSON), &value); err != nil {
		return AudioRates{}, err
	}
	if value.Items == nil {
		value.Items = []AudioRate{}
	}
	value.AdvancedPricingVersion = 1
	return value, nil
}

func (s *Service) PublicAudioRates() ([]PublicAudioRate, error) {
	rates, err := s.LoadAudioRates()
	if err != nil {
		return nil, err
	}
	result := make([]PublicAudioRate, 0, len(rates.Items))
	for _, rate := range rates.Items {
		result = append(result, PublicAudioRate{ModelKey: rate.ModelKey, Voice: rate.Voice, Format: rate.Format, PointsPerThousand: rate.PointsPerThousand, AdvancedRates: publicAudioAdvancedRates(rate)})
	}
	return result, nil
}

func (s *Service) SaveAudioRates(expectedRevision int64, items []AudioRate, actorID string) (AudioRates, error) {
	if expectedRevision < 0 || len(items) > 1000 {
		return AudioRates{}, ErrInvalid
	}
	clean := make([]AudioRate, 0, len(items))
	seen := make(map[string]bool, len(items))
	for _, item := range items {
		item.ModelKey = strings.TrimSpace(item.ModelKey)
		item.Voice = strings.TrimSpace(item.Voice)
		item.Format = strings.ToLower(strings.TrimSpace(item.Format))
		parts := strings.SplitN(item.ModelKey, "::", 2)
		if len(parts) != 2 || strings.TrimSpace(parts[0]) == "" || strings.TrimSpace(parts[1]) == "" || len(item.ModelKey) > 240 || strings.IndexFunc(item.ModelKey, unicode.IsControl) >= 0 || item.Voice == "" || len(item.Voice) > 120 || strings.IndexFunc(item.Voice, unicode.IsControl) >= 0 {
			return AudioRates{}, fmt.Errorf("%w：请选择模型并填写音色", ErrInvalid)
		}
		if !validAudioFormat(item.Format) {
			return AudioRates{}, fmt.Errorf("%w：请选择支持的配音格式", ErrInvalid)
		}
		if item.PointsPerThousand < 0 || item.PointsPerThousand > 10000000 || item.APICostMicrosPerThousand < 0 || item.APICostMicrosPerThousand > 1000000000000 {
			return AudioRates{}, fmt.Errorf("%w：积分和 API 成本必须是有效的非负数", ErrInvalid)
		}
		if err := normalizeAudioAdvancedRates(item.AdvancedRates); err != nil {
			return AudioRates{}, err
		}
		key := item.ModelKey + "\x00" + item.Voice + "\x00" + item.Format
		if seen[key] {
			return AudioRates{}, fmt.Errorf("%w：同一模型、音色和格式不能重复设置", ErrInvalid)
		}
		seen[key] = true
		clean = append(clean, item)
	}
	result := AudioRates{Revision: expectedRevision + 1, AdvancedPricingVersion: 1, Items: clean}
	encoded, err := json.Marshal(result)
	if err != nil {
		return AudioRates{}, err
	}
	err = s.saveVersionedRates(audioSettingKey, expectedRevision, encoded, actorID, func(raw string) (int64, error) {
		var previous AudioRates
		err := json.Unmarshal([]byte(raw), &previous)
		return previous.Revision, err
	})
	return result, err
}

func (s *Service) saveVersionedRates(key string, expectedRevision int64, encoded []byte, actorID string, revision func(string) (int64, error)) error {
	return s.db.Transaction(func(tx *gorm.DB) error {
		var current model.SystemSetting
		err := tx.First(&current, "key = ?", key).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			if expectedRevision != 0 {
				return ErrConflict
			}
			created := tx.Clauses(clause.OnConflict{DoNothing: true}).Create(&model.SystemSetting{Key: key, ValueJSON: string(encoded), UpdatedBy: actorID})
			if created.Error != nil {
				return created.Error
			}
			if created.RowsAffected != 1 {
				return ErrConflict
			}
			return nil
		}
		if err != nil {
			return err
		}
		previous, err := revision(current.ValueJSON)
		if err != nil {
			return err
		}
		if previous != expectedRevision {
			return ErrConflict
		}
		updated := tx.Model(&model.SystemSetting{}).Where("key = ? AND value_json = ?", key, current.ValueJSON).Updates(map[string]any{"value_json": string(encoded), "updated_by": actorID})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrConflict
		}
		return nil
	})
}

type Target struct {
	ModelKey        string            `json:"modelKey"`
	Kind            string            `json:"kind"`
	Text            string            `json:"text,omitempty"`
	Parameters      map[string]string `json:"parameters"`
	ReferenceImages int               `json:"referenceImages,omitempty"`
	ReferenceVideos int               `json:"referenceVideos,omitempty"`
	ReferenceAudios int               `json:"referenceAudios,omitempty"`
	HasMask         bool              `json:"hasMask,omitempty"`
}

type Estimate struct {
	Amount *int64 `json:"amount"`
	Label  string `json:"label"`
	Basis  string `json:"basis"`
	Text   string `json:"text"`
}

type Summary struct {
	Amount  int64  `json:"amount"`
	Priced  int    `json:"priced"`
	Unknown int    `json:"unknown"`
	Text    string `json:"text"`
}

type Result struct {
	Items   []Estimate `json:"items"`
	Summary Summary    `json:"summary"`
}

type Quote struct {
	RateRevision             int64  `json:"rateRevision"`
	ModelKey                 string `json:"modelKey"`
	Kind                     string `json:"kind"`
	Size                     string `json:"size,omitempty"`
	Quality                  string `json:"quality,omitempty"`
	HasMask                  bool   `json:"hasMask,omitempty"`
	TransparentBackground    bool   `json:"transparentBackground,omitempty"`
	PointsPerImage           int64  `json:"pointsPerImage,omitempty"`
	AudioVoice               string `json:"audioVoice,omitempty"`
	AudioFormat              string `json:"audioFormat,omitempty"`
	AudioSpeed               string `json:"audioSpeed,omitempty"`
	AudioPitch               string `json:"audioPitch,omitempty"`
	AudioVolume              string `json:"audioVolume,omitempty"`
	TextCharacters           int64  `json:"textCharacters,omitempty"`
	PointsPerThousand        int64  `json:"pointsPerThousand,omitempty"`
	Resolution               string `json:"resolution"`
	AspectRatio              string `json:"aspectRatio,omitempty"`
	GenerateAudio            bool   `json:"generateAudio"`
	DurationMs               int64  `json:"durationMs"`
	Points                   int64  `json:"points"`
	PointsPerSecond          int64  `json:"pointsPerSecond"`
	APICostMicros            int64  `json:"-"`
	APICostMicrosPerSec      int64  `json:"-"`
	APICostMicrosPerThousand int64  `json:"-"`
	AllowImageReferences     bool   `json:"-"`
	AllowVideoReferences     bool   `json:"-"`
	AllowAudioReferences     bool   `json:"-"`
	ReferenceImages          int    `json:"referenceImages,omitempty"`
	ReferenceVideos          int    `json:"referenceVideos,omitempty"`
	ReferenceAudios          int    `json:"referenceAudios,omitempty"`
	ImageReferenceSnapshot   string `json:"-"`
	MediaReferenceSnapshot   string `json:"-"`
}

func (s *Service) Quote(target Target) (Quote, error) {
	if target.Kind == "audio" {
		rates, err := s.LoadAudioRates()
		if err != nil {
			return Quote{}, err
		}
		return quoteAudio(rates, target)
	}
	if target.Kind == "image" {
		rates, err := s.LoadImageRates()
		if err != nil {
			return Quote{}, err
		}
		return quoteImage(rates, target)
	}
	rates, err := s.Load()
	if err != nil {
		return Quote{}, err
	}
	return quote(rates, target)
}

func quoteAudio(rates AudioRates, target Target) (Quote, error) {
	voice := strings.TrimSpace(target.Parameters["audioVoice"])
	format := strings.ToLower(strings.TrimSpace(target.Parameters["audioFormat"]))
	characters := int64(utf8.RuneCountInString(target.Text))
	if target.Kind != "audio" || !utf8.ValidString(target.Text) || strings.TrimSpace(target.Text) == "" || characters <= 0 || characters > 50000 || voice == "" || format == "" || target.ReferenceImages != 0 || target.ReferenceVideos != 0 || target.ReferenceAudios < 0 || target.ReferenceAudios > 16 || target.HasMask || (target.Parameters["count"] != "" && target.Parameters["count"] != "1") {
		return Quote{}, ErrInvalid
	}
	for key, value := range target.Parameters {
		switch key {
		case "audioVoice", "audioFormat", "audioSpeed", "audioPitch", "audioVolume", "count":
		default:
			if strings.TrimSpace(value) != "" {
				return Quote{}, ErrInvalid
			}
		}
	}
	speed, pitch, volume, err := audioParameters(target.Parameters)
	if err != nil {
		return Quote{}, err
	}
	for _, rate := range rates.Items {
		if rate.ModelKey == strings.TrimSpace(target.ModelKey) && rate.Voice == voice && rate.Format == format {
			points, cost, err := audioAdvancedPrice(rate, speed, pitch, volume, target.ReferenceAudios)
			if err != nil || points < 0 || points > 10000000 || cost < 0 || cost > 1000000000000 {
				return Quote{}, ErrInvalid
			}
			return Quote{RateRevision: rates.Revision, ModelKey: rate.ModelKey, Kind: "audio", AudioVoice: voice, AudioFormat: format, AudioSpeed: speed, AudioPitch: pitch, AudioVolume: volume, ReferenceAudios: target.ReferenceAudios, AllowAudioReferences: target.ReferenceAudios > 0, TextCharacters: characters, PointsPerThousand: points,
				Points: (points*characters + 999) / 1000, APICostMicros: (cost*characters + 999) / 1000, APICostMicrosPerThousand: cost}, nil
		}
	}
	return Quote{}, ErrInvalid
}

func quoteImage(rates ImageRates, target Target) (Quote, error) {
	size := strings.ToLower(strings.TrimSpace(target.Parameters["size"]))
	quality := strings.ToLower(strings.TrimSpace(target.Parameters["quality"]))
	if target.Kind != "image" || target.ReferenceImages < 0 || target.ReferenceImages > 16 || (target.HasMask && target.ReferenceImages == 0) || target.ReferenceVideos != 0 || target.ReferenceAudios != 0 || !imageSizePattern.MatchString(size) || !validResolution(quality) || quality == "auto" || (target.Parameters["count"] != "" && target.Parameters["count"] != "1") {
		return Quote{}, ErrInvalid
	}
	for key, value := range target.Parameters {
		switch key {
		case "size", "quality", "count":
		case "transparentBackground":
			if value != "" && value != "false" && value != "true" {
				return Quote{}, ErrInvalid
			}
		default:
			if strings.TrimSpace(value) != "" {
				return Quote{}, ErrInvalid
			}
		}
	}
	for _, rate := range rates.Items {
		if rate.ModelKey == strings.TrimSpace(target.ModelKey) && rate.Size == size && rate.Quality == quality {
			pointsPerImage, cost := rate.PointsPerImage, rate.APICostMicros
			if target.HasMask || target.Parameters["transparentBackground"] == "true" {
				var err error
				pointsPerImage, cost, err = advancedImagePrice(rate, target)
				if err != nil {
					return Quote{}, err
				}
			} else if target.ReferenceImages == 1 && !rate.AllowReferenceImage {
				return Quote{}, ErrInvalid
			} else if target.ReferenceImages > 1 {
				found := false
				for _, reference := range rate.ReferenceRates {
					if reference.ReferenceImages == target.ReferenceImages {
						pointsPerImage, cost, found = reference.PointsPerImage, reference.APICostMicros, true
						break
					}
				}
				if !found {
					return Quote{}, ErrInvalid
				}
			}
			if pointsPerImage < 0 || pointsPerImage > 10000000 || cost < 0 || cost > 1000000000000 {
				return Quote{}, ErrInvalid
			}
			return Quote{RateRevision: rates.Revision, ModelKey: rate.ModelKey, Kind: "image", Size: size, Quality: quality, HasMask: target.HasMask, TransparentBackground: target.Parameters["transparentBackground"] == "true", Points: pointsPerImage, PointsPerImage: pointsPerImage, APICostMicros: cost, AllowImageReferences: target.ReferenceImages > 0 || rate.AllowReferenceImage, ReferenceImages: target.ReferenceImages}, nil
		}
	}
	return Quote{}, ErrInvalid
}

func quote(rates Rates, target Target) (Quote, error) {
	generateAudio := strings.TrimSpace(target.Parameters["generateAudio"])
	if target.Kind != "video" || (target.Parameters["count"] != "" && target.Parameters["count"] != "1") || (generateAudio != "" && generateAudio != "false" && generateAudio != "true") {
		return Quote{}, ErrInvalid
	}
	resolution := normalizeResolution(target.Parameters["vquality"])
	aspectRatio := strings.TrimSpace(target.Parameters["size"])
	if aspectRatio == "" {
		aspectRatio = "16:9"
	}
	if aspectRatio != "16:9" && aspectRatio != "9:16" {
		return Quote{}, ErrInvalid
	}
	seconds, err := strconv.ParseFloat(strings.TrimSpace(target.Parameters["seconds"]), 64)
	if err != nil || math.IsNaN(seconds) || math.IsInf(seconds, 0) || seconds <= 0 || seconds > 3600 {
		return Quote{}, ErrInvalid
	}
	milliseconds := int64(math.Round(seconds * 1000))
	if milliseconds <= 0 || math.Abs(float64(milliseconds)-seconds*1000) >= 0.000001 {
		return Quote{}, ErrInvalid
	}
	modelKey := strings.TrimSpace(target.ModelKey)
	for _, rate := range rates.Items {
		if rate.ModelKey == modelKey && rate.Resolution == resolution {
			rate, err = videoRateForReferences(rate, target)
			if err != nil {
				return Quote{}, err
			}
			if (aspectRatio == "9:16" && !rate.AllowPortrait) || (generateAudio == "true" && !rate.AllowGenerateAudio) || rate.PointsPerSecond < 0 || rate.PointsPerSecond > 10000000 || rate.APICostMicros < 0 || rate.APICostMicros > 1000000000000 {
				return Quote{}, ErrInvalid
			}
			return Quote{RateRevision: rates.Revision, ModelKey: modelKey, Kind: "video", Resolution: resolution, AspectRatio: aspectRatio, GenerateAudio: generateAudio == "true", DurationMs: milliseconds,
				Points: (rate.PointsPerSecond*milliseconds + 999) / 1000, PointsPerSecond: rate.PointsPerSecond,
				APICostMicros: (rate.APICostMicros*milliseconds + 999) / 1000, APICostMicrosPerSec: rate.APICostMicros, AllowImageReferences: rate.AllowImageReferences,
				AllowVideoReferences: rate.AllowVideoReferences, AllowAudioReferences: rate.AllowAudioReferences, ReferenceImages: target.ReferenceImages, ReferenceVideos: target.ReferenceVideos, ReferenceAudios: target.ReferenceAudios}, nil
		}
	}
	return Quote{}, ErrInvalid
}

func (s *Service) Estimate(targets []Target) (Result, error) {
	if len(targets) == 0 || len(targets) > 2000 {
		return Result{}, fmt.Errorf("%w：估算请求数量必须在 1 到 2000 之间", ErrInvalid)
	}
	rates, err := s.Load()
	if err != nil {
		return Result{}, err
	}
	var imageRates ImageRates
	var audioRates AudioRates
	var imageLoaded, audioLoaded bool
	for _, target := range targets {
		switch {
		case target.Kind == "image" && !imageLoaded:
			imageRates, err = s.LoadImageRates()
			imageLoaded = true
		case target.Kind == "audio" && !audioLoaded:
			audioRates, err = s.LoadAudioRates()
			audioLoaded = true
		}
		if err != nil {
			return Result{}, err
		}
	}
	result := Result{Items: make([]Estimate, 0, len(targets))}
	for _, target := range targets {
		if target.ReferenceImages < 0 || target.ReferenceVideos < 0 || target.ReferenceAudios < 0 {
			return Result{}, fmt.Errorf("%w：参考素材数量不能为负数", ErrInvalid)
		}
		item := Estimate{Label: "积分未配置", Basis: "当前模型或参数尚未设置积分", Text: "当前模型或参数尚未设置积分；积分扣减尚未启用"}
		quoted, err := quote(rates, target)
		switch target.Kind {
		case "image":
			quoted, err = quoteImage(imageRates, target)
		case "audio":
			quoted, err = quoteAudio(audioRates, target)
		}
		if target.Kind == "video" {
			if strings.TrimSpace(target.Parameters["size"]) == "" || (target.ReferenceImages > 0 && !quoted.AllowImageReferences) || (target.ReferenceVideos > 0 && !quoted.AllowVideoReferences) || (target.ReferenceAudios > 0 && !quoted.AllowAudioReferences) {
				err = ErrInvalid
			}
		} else if target.Kind != "image" && target.Kind != "audio" && (target.ReferenceImages > 0 || target.ReferenceVideos > 0 || target.ReferenceAudios > 0) {
			err = ErrInvalid
		}
		if err != nil {
			result.Summary.Unknown++
		} else {
			seconds := strconv.FormatFloat(float64(quoted.DurationMs)/1000, 'f', -1, 64)
			basis := fmt.Sprintf("%s · %s，%s 秒 × %d 积分/秒", quoted.Resolution, quoted.AspectRatio, seconds, quoted.PointsPerSecond)
			if quoted.Kind == "video" && quoted.GenerateAudio {
				basis += "，生成声音"
			}
			if quoted.Kind == "image" {
				basis = fmt.Sprintf("%s · %s，%d 积分/张", quoted.Size, quoted.Quality, quoted.PointsPerImage)
				if quoted.ReferenceImages > 0 {
					basis += fmt.Sprintf("，%d 张参考图", quoted.ReferenceImages)
				}
			} else if quoted.Kind == "audio" {
				basis = fmt.Sprintf("%s，%d 字符 · %d 积分/千字符，语速 %s、音高 %s、音量 %s、参考音频 %d 个", quoted.AudioVoice, quoted.TextCharacters, quoted.PointsPerThousand, quoted.AudioSpeed, quoted.AudioPitch, quoted.AudioVolume, quoted.ReferenceAudios)
			}
			item = Estimate{Amount: &quoted.Points, Label: fmt.Sprintf("预览 %d 积分", quoted.Points), Basis: basis, Text: fmt.Sprintf("积分预览 %d 积分（%s）；积分扣减尚未启用", quoted.Points, basis)}
			result.Summary.Amount += quoted.Points
			result.Summary.Priced++
		}
		result.Items = append(result.Items, item)
	}
	if result.Summary.Unknown > 0 {
		result.Summary.Text = fmt.Sprintf("预计积分：已配置部分 %d 积分，另有 %d 项未配置；积分扣减尚未启用", result.Summary.Amount, result.Summary.Unknown)
	} else {
		result.Summary.Text = fmt.Sprintf("预计积分：%d 积分；积分扣减尚未启用", result.Summary.Amount)
	}
	return result, nil
}

func validAudioFormat(value string) bool {
	switch value {
	case "mp3", "wav", "opus", "aac", "flac":
		return true
	default:
		return false
	}
}

func normalizeResolution(value string) string {
	value = strings.ToLower(strings.TrimSpace(value))
	if resolutionPattern.MatchString(value) && !strings.HasSuffix(value, "p") {
		return value + "p"
	}
	return value
}

func validResolution(value string) bool {
	if value == "" || len([]rune(value)) > 40 {
		return false
	}
	for _, ch := range value {
		if !unicode.IsLetter(ch) && !unicode.IsDigit(ch) && ch != '-' && ch != '_' && ch != '.' {
			return false
		}
	}
	return true
}

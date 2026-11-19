package team

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
	"gorm.io/gorm/clause"
)

const (
	teamTranscriptionRatesKey   = "team_transcription_point_rates"
	teamTranscriptionCatalogKey = "team_transcription_model_catalog"
)

type TeamTranscriptionConnection interface {
	BeefTV() *beeftv.Service
}

type TeamTranscriptionRate struct {
	ModelID         string `json:"modelId"`
	PointsPerMinute int64  `json:"pointsPerMinute"`
}

type TeamTranscriptionRates struct {
	Revision int64                   `json:"revision"`
	Items    []TeamTranscriptionRate `json:"items"`
}

type TeamTranscriptionModel struct {
	ID              string `json:"id"`
	DisplayName     string `json:"displayName"`
	PointsPerMinute int64  `json:"pointsPerMinute,omitempty"`
}

type teamTranscriptionCatalog struct {
	Revision              int64                    `json:"revision"`
	ConnectionFingerprint string                   `json:"connectionFingerprint"`
	TargetFingerprint     string                   `json:"targetFingerprint"`
	Models                []TeamTranscriptionModel `json:"models"`
}

type TeamTranscriptionPricing struct {
	db         *gorm.DB
	connection TeamTranscriptionConnection
}

func NewTeamTranscriptionPricing(db *gorm.DB, connection TeamTranscriptionConnection) *TeamTranscriptionPricing {
	return &TeamTranscriptionPricing{db: db, connection: connection}
}

func validTranscriptionModelID(value string) bool {
	return value != "" && value == strings.TrimSpace(value) && len(value) <= 240 && utf8.ValidString(value) && strings.IndexFunc(value, unicode.IsControl) < 0
}

func decodeTranscriptionRates(raw string) (TeamTranscriptionRates, error) {
	var rates TeamTranscriptionRates
	if json.Unmarshal([]byte(raw), &rates) != nil || rates.Revision < 1 || rates.Revision > 9007199254740991 || len(rates.Items) > 1000 {
		return rates, ErrInvalid
	}
	seen := map[string]bool{}
	for _, item := range rates.Items {
		if !validTranscriptionModelID(item.ModelID) || item.PointsPerMinute <= 0 || item.PointsPerMinute > 10000000 || seen[item.ModelID] {
			return rates, ErrInvalid
		}
		seen[item.ModelID] = true
	}
	if rates.Items == nil {
		rates.Items = []TeamTranscriptionRate{}
	}
	return rates, nil
}

func loadTranscriptionRates(tx *gorm.DB) (TeamTranscriptionRates, error) {
	var row model.SystemSetting
	err := tx.First(&row, "key = ?", teamTranscriptionRatesKey).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return TeamTranscriptionRates{Items: []TeamTranscriptionRate{}}, nil
	}
	if err != nil {
		return TeamTranscriptionRates{}, err
	}
	return decodeTranscriptionRates(row.ValueJSON)
}

func (s *TeamTranscriptionPricing) Load() (TeamTranscriptionRates, error) {
	if s == nil || s.db == nil {
		return TeamTranscriptionRates{}, ErrInvalid
	}
	return loadTranscriptionRates(s.db)
}

func (s *TeamTranscriptionPricing) Save(expected int64, items []TeamTranscriptionRate, actorID string) (TeamTranscriptionRates, error) {
	if s == nil || s.db == nil || expected < 0 || expected >= 9007199254740991 || strings.TrimSpace(actorID) == "" || items == nil || len(items) > 1000 {
		return TeamTranscriptionRates{}, ErrInvalid
	}
	result := TeamTranscriptionRates{Revision: expected + 1, Items: append([]TeamTranscriptionRate{}, items...)}
	encoded, err := json.Marshal(result)
	if err != nil {
		return TeamTranscriptionRates{}, err
	}
	if _, err := decodeTranscriptionRates(string(encoded)); err != nil {
		return TeamTranscriptionRates{}, fmt.Errorf("%w：请填写有效的模型和每分钟积分", ErrInvalid)
	}
	err = saveTranscriptionSetting(s.db, teamTranscriptionRatesKey, expected, string(encoded), actorID, func(raw string) (int64, error) {
		rates, err := decodeTranscriptionRates(raw)
		return rates.Revision, err
	})
	return result, err
}

func saveTranscriptionSetting(db *gorm.DB, key string, expected int64, value, actorID string, revision func(string) (int64, error)) error {
	return db.Transaction(func(tx *gorm.DB) error {
		var current model.SystemSetting
		err := tx.First(&current, "key = ?", key).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			if expected != 0 {
				return ErrPointOperationConflict
			}
			created := tx.Clauses(clause.OnConflict{DoNothing: true}).Create(&model.SystemSetting{Key: key, ValueJSON: value, UpdatedBy: actorID})
			if created.Error != nil {
				return created.Error
			}
			if created.RowsAffected != 1 {
				return ErrPointOperationConflict
			}
			return nil
		}
		if err != nil {
			return err
		}
		oldRevision, err := revision(current.ValueJSON)
		if err != nil {
			return err
		}
		if oldRevision != expected {
			return ErrPointOperationConflict
		}
		updated := tx.Model(&model.SystemSetting{}).Where("key = ? AND value_json = ?", key, current.ValueJSON).Updates(map[string]any{"value_json": value, "updated_by": actorID})
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrPointOperationConflict
		}
		return nil
	})
}

func loadTranscriptionCatalog(tx *gorm.DB) (teamTranscriptionCatalog, error) {
	var row model.SystemSetting
	if err := tx.First(&row, "key = ?", teamTranscriptionCatalogKey).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return teamTranscriptionCatalog{}, nil
		}
		return teamTranscriptionCatalog{}, err
	}
	var catalog teamTranscriptionCatalog
	if json.Unmarshal([]byte(row.ValueJSON), &catalog) != nil || catalog.Revision < 1 || len(catalog.ConnectionFingerprint) != 64 || len(catalog.TargetFingerprint) != 64 || len(catalog.Models) > 1000 {
		return catalog, ErrInvalid
	}
	seen := map[string]bool{}
	for _, item := range catalog.Models {
		if !validTranscriptionModelID(item.ID) || seen[item.ID] || len(item.DisplayName) > 240 || item.PointsPerMinute != 0 {
			return catalog, ErrInvalid
		}
		seen[item.ID] = true
	}
	return catalog, nil
}

func (s *TeamTranscriptionPricing) RefreshCatalog(ctx context.Context, actorID string) ([]TeamTranscriptionModel, error) {
	if s == nil || s.db == nil || s.connection == nil || s.connection.BeefTV() == nil || strings.TrimSpace(actorID) == "" {
		return nil, errors.New("请先连接云端转写服务")
	}
	beef := s.connection.BeefTV()
	before, err := beef.Resolve()
	if err != nil {
		return nil, err
	}
	connectionHash, targetHash, err := transcription.TeamCloudConnectionFingerprint(before)
	if err != nil {
		return nil, err
	}
	items, err := beef.RefreshCatalog(ctx)
	if err != nil {
		return nil, err
	}
	after, err := beef.Resolve()
	if err != nil {
		return nil, err
	}
	latestConnection, latestTarget, err := transcription.TeamCloudConnectionFingerprint(after)
	if err != nil || connectionHash != latestConnection || targetHash != latestTarget {
		return nil, errors.New("云端转写连接已变化，请重新读取模型目录")
	}
	models := make([]TeamTranscriptionModel, 0)
	seen := map[string]bool{}
	for _, item := range items {
		if !validTranscriptionModelID(item.ID) || seen[item.ID] {
			continue
		}
		for _, endpoint := range item.SupportedEndpointTypes {
			if endpoint == "audio.transcriptions" {
				name := strings.TrimSpace(item.DisplayName)
				if name == "" || len(name) > 240 {
					name = item.ID
				}
				models = append(models, TeamTranscriptionModel{ID: item.ID, DisplayName: name})
				seen[item.ID] = true
				break
			}
		}
	}
	if len(models) > 1000 {
		return nil, ErrInvalid
	}
	current, err := loadTranscriptionCatalog(s.db)
	if err != nil {
		return nil, err
	}
	next := teamTranscriptionCatalog{Revision: current.Revision + 1, ConnectionFingerprint: connectionHash, TargetFingerprint: targetHash, Models: models}
	encoded, err := json.Marshal(next)
	if err != nil {
		return nil, err
	}
	if err := saveTranscriptionSetting(s.db, teamTranscriptionCatalogKey, current.Revision, string(encoded), actorID, func(raw string) (int64, error) {
		var value teamTranscriptionCatalog
		if err := json.Unmarshal([]byte(raw), &value); err != nil {
			return 0, err
		}
		return value.Revision, nil
	}); err != nil {
		return nil, err
	}
	return models, nil
}

func (s *CanvasWorkspace) CloudTranscriptionModels(token string) ([]TeamTranscriptionModel, error) {
	result := []TeamTranscriptionModel{}
	err := s.scopedDB(token, false, func(tx *gorm.DB, _ model.TeamMember) error {
		catalog, err := loadTranscriptionCatalog(tx)
		if err != nil {
			return err
		}
		rates, err := loadTranscriptionRates(tx)
		if err != nil {
			return err
		}
		for _, item := range catalog.Models {
			for _, rate := range rates.Items {
				if item.ID == rate.ModelID {
					item.PointsPerMinute = rate.PointsPerMinute
					result = append(result, item)
				}
			}
		}
		return nil
	})
	return result, err
}

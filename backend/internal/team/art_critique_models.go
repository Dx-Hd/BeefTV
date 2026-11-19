package team

import (
	"sort"
	"strings"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"

	"gorm.io/gorm"
)

type ArtCritiqueModelStage struct {
	Stage  string `json:"stage"`
	Points int64  `json:"points"`
}

type ArtCritiqueModelView struct {
	ModelKey        string                  `json:"modelKey"`
	DisplayName     string                  `json:"displayName"`
	ConfigRevision  int64                   `json:"configRevision"`
	RateRevision    int64                   `json:"rateRevision"`
	MaxOutputTokens int                     `json:"maxOutputTokens"`
	MaxImageBytes   int64                   `json:"maxImageBytes"`
	MaxImagePixels  int64                   `json:"maxImagePixels"`
	Stages          []ArtCritiqueModelStage `json:"stages"`
}

func (g *Generation) ArtCritiqueModels(token string) ([]ArtCritiqueModelView, error) {
	models := []ArtCritiqueModelView{}
	if g == nil || g.db == nil || g.binder == nil {
		return models, ErrGenerationMode
	}
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := authenticate(tx, token)
		if err != nil {
			return err
		}
		if _, err := authorize(tx, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		domain, ok := g.binder.BindDomain(tx).(interface {
			TeamTextModel(string) (generation.Config, int64, error)
		})
		if !ok {
			return ErrGenerationMode
		}
		rates, err := points.New(tx).LoadArtCritiqueRates()
		if err != nil {
			return err
		}
		byModel := map[string]map[string]points.ArtCritiqueRate{}
		for _, rate := range rates.Items {
			if byModel[rate.ModelKey] == nil {
				byModel[rate.ModelKey] = map[string]points.ArtCritiqueRate{}
			}
			byModel[rate.ModelKey][rate.Stage] = rate
		}
		keys := make([]string, 0, len(byModel))
		for key := range byModel {
			keys = append(keys, key)
		}
		sort.Strings(keys)
		for _, key := range keys {
			items := byModel[key]
			if len(items) != len(artCritiqueStageOrder) {
				continue
			}
			config, revision, err := domain.TeamTextModel(key)
			channel, name := modelcatalog.SplitModelKey(key)
			if err != nil || revision < 0 || name == "" || channel == "" || config.Model != name || (config.ChannelID != "" && config.ChannelID != channel) || config.InterfaceType != string(model.ChannelInterfaceChatCompletion) || strings.TrimSpace(config.APIKey) == "" {
				continue
			}
			view := ArtCritiqueModelView{ModelKey: key, DisplayName: name, ConfigRevision: revision, RateRevision: rates.Revision, Stages: []ArtCritiqueModelStage{}}
			for index, stage := range artCritiqueStageOrder {
				rate, exists := items[stage]
				if !exists {
					view.Stages = nil
					break
				}
				if index == 0 || rate.MaxOutputTokens < view.MaxOutputTokens {
					view.MaxOutputTokens = rate.MaxOutputTokens
				}
				if index == 0 || rate.MaxImageBytes < view.MaxImageBytes {
					view.MaxImageBytes = rate.MaxImageBytes
				}
				if index == 0 || rate.MaxImagePixels < view.MaxImagePixels {
					view.MaxImagePixels = rate.MaxImagePixels
				}
				view.Stages = append(view.Stages, ArtCritiqueModelStage{Stage: stage, Points: rate.PointsPerCall})
			}
			if len(view.Stages) == len(artCritiqueStageOrder) {
				models = append(models, view)
			}
		}
		return nil
	})
	return models, err
}

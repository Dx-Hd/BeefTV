package task

import (
	"encoding/json"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

func validateTeamCloudPricing(tx *gorm.DB, quote model.TeamTranscriptionQuote) error {
	if quote.AudioSamples < 1 || quote.AudioSamples > transcription.TeamCloudMaxPCMBytes/2 || quote.PointsPerMinute < 1 || quote.PointsPerMinute > 10000000 || quote.Points != (quote.AudioSamples*quote.PointsPerMinute+transcription.TeamCloudSampleRate*60-1)/(transcription.TeamCloudSampleRate*60) {
		return ErrTeamCloudTranscriptionFence
	}
	var row model.SystemSetting
	if err := tx.First(&row, "key = ?", "team_transcription_point_rates").Error; err != nil {
		return ErrTeamCloudTranscriptionFence
	}
	var rates struct {
		Revision int64 `json:"revision"`
		Items    []struct {
			ModelID         string `json:"modelId"`
			PointsPerMinute int64  `json:"pointsPerMinute"`
		} `json:"items"`
	}
	if json.Unmarshal([]byte(row.ValueJSON), &rates) != nil || rates.Revision != quote.RateRevision {
		return ErrTeamCloudTranscriptionFence
	}
	matches := 0
	for _, item := range rates.Items {
		if item.ModelID == quote.ModelID && item.PointsPerMinute == quote.PointsPerMinute {
			matches++
		}
	}
	if matches != 1 {
		return ErrTeamCloudTranscriptionFence
	}
	row = model.SystemSetting{}
	if err := tx.First(&row, "key = ?", "team_transcription_model_catalog").Error; err != nil {
		return ErrTeamCloudTranscriptionFence
	}
	var catalog struct {
		Revision              int64  `json:"revision"`
		ConnectionFingerprint string `json:"connectionFingerprint"`
		TargetFingerprint     string `json:"targetFingerprint"`
		Models                []struct {
			ID string `json:"id"`
		} `json:"models"`
	}
	if json.Unmarshal([]byte(row.ValueJSON), &catalog) != nil || catalog.Revision != quote.CatalogRevision || catalog.ConnectionFingerprint != quote.ConnectionFingerprint || catalog.TargetFingerprint != quote.TargetFingerprint {
		return ErrTeamCloudTranscriptionFence
	}
	matches = 0
	for _, item := range catalog.Models {
		if item.ID == quote.ModelID {
			matches++
		}
	}
	if matches != 1 {
		return ErrTeamCloudTranscriptionFence
	}
	return nil
}

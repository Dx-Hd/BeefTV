package generation

import (
	"context"
	"encoding/json"
	"math"
	"strconv"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/protocol"
)

func pricedAudioNumber(value string, fallback float64) (float64, bool) {
	value = strings.TrimSpace(value)
	if value == "" {
		return fallback, true
	}
	parsed, err := strconv.ParseFloat(value, 64)
	return parsed, err == nil && !math.IsNaN(parsed) && !math.IsInf(parsed, 0)
}

func (g *TeamPricingGuard) checkAudioSpec(ctx context.Context, config Config, spec *protocol.RequestSpec, body map[string]any, charge *model.TeamGenerationCharge) error {
	speed, valid := pricedAudioNumber(charge.AudioSpeed, 1)
	configSpeed, speedValid := pricedAudioNumber(config.AudioSpeed, 1)
	pitch, pitchValid := pricedAudioNumber(charge.AudioPitch, 0)
	configPitch, configPitchValid := pricedAudioNumber(config.AudioPitch, 0)
	volume, volumeValid := pricedAudioNumber(charge.AudioVolume, 1)
	configVolume, configVolumeValid := pricedAudioNumber(config.AudioVolume, 1)
	if !valid || !speedValid || speed <= 0 || speed != configSpeed || !pitchValid || !configPitchValid || pitch != 0 || configPitch != 0 || !volumeValid || !configVolumeValid || volume != 1 || configVolume != 1 || config.AudioInstructions != "" || charge.MediaReferenceSnapshot != "" {
		return errTeamPricingMismatch
	}
	if config.InterfaceType != string(model.ChannelInterfaceOpenAIAudio) || spec.Path != "/v1/audio/speech" || body["voice"] != charge.AudioVoice || body["response_format"] != charge.AudioFormat || body["speed"] != speed {
		return errTeamPricingMismatch
	}
	for key := range body {
		switch key {
		case "model", "input", "voice", "response_format", "speed":
		default:
			return errTeamPricingMismatch
		}
	}
	text, ok := body["input"].(string)
	if !ok || int64(utf8.RuneCountInString(text)) != charge.TextCharacters {
		return errTeamPricingMismatch
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var admitted struct {
		Prompt string `json:"prompt"`
		model.TeamMediaReferences
		Config struct {
			AudioSpeed  string `json:"audioSpeed"`
			AudioPitch  string `json:"audioPitch"`
			AudioVolume string `json:"audioVolume"`
		} `json:"config"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || admitted.Prompt != text || admitted.TeamMediaReferences.Snapshot() != "" {
		return errTeamPricingMismatch
	}
	admittedSpeed, speedValid := pricedAudioNumber(admitted.Config.AudioSpeed, 1)
	admittedPitch, pitchValid := pricedAudioNumber(admitted.Config.AudioPitch, 0)
	admittedVolume, volumeValid := pricedAudioNumber(admitted.Config.AudioVolume, 1)
	if !speedValid || admittedSpeed != speed || !pitchValid || admittedPitch != 0 || !volumeValid || admittedVolume != 1 {
		return errTeamPricingMismatch
	}
	return nil
}

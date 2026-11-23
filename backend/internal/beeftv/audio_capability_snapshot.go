package beeftv

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"strings"
)

func ReadManagedAudioCapability(read func() ([]byte, error), modelID string) (MediaModelCapability, error) {
	body, err := read()
	if err != nil {
		return MediaModelCapability{}, err
	}
	return ManagedAudioCapability(body, modelID)
}

// ManagedAudioCapability reads only the authorized account's saved model
// declaration; absent, ambiguous or disabled entries cannot authorize a send.
func ManagedAudioCapability(body []byte, modelID string) (MediaModelCapability, error) {
	var snapshot struct {
		Channels []struct {
			ID       string   `json:"id"`
			Enabled  *bool    `json:"enabled"`
			Models   []string `json:"models"`
			Profiles []struct {
				Model        string                     `json:"model"`
				Capability   string                     `json:"capability"`
				Version      string                     `json:"mediaCapabilitiesVersion"`
				Capabilities map[string]MediaCapability `json:"mediaCapabilities"`
			} `json:"modelProfiles"`
		} `json:"channels"`
	}
	invalid := errors.New("音频模型能力不可用")
	if json.Unmarshal(body, &snapshot) != nil || modelID == "" {
		return MediaModelCapability{}, invalid
	}
	var result MediaModelCapability
	channels, models, profiles := 0, 0, 0
	for _, channel := range snapshot.Channels {
		if channel.ID != ChannelID {
			continue
		}
		channels++
		if channel.Enabled != nil && !*channel.Enabled {
			return result, invalid
		}
		for _, id := range channel.Models {
			if id == modelID {
				models++
			}
		}
		for _, profile := range channel.Profiles {
			if profile.Model == modelID {
				profiles++
				if profile.Capability != "audio" {
					return result, invalid
				}
				result = MediaModelCapability{Version: profile.Version, Capabilities: profile.Capabilities}
			}
		}
	}
	if channels != 1 || models != 1 || profiles != 1 || strings.TrimSpace(result.Version) == "" {
		return MediaModelCapability{}, invalid
	}
	if _, ok := result.Capabilities["audio"]; !ok {
		return MediaModelCapability{}, invalid
	}
	return result, nil
}

func ManagedAudioCapabilityHash(model MediaModelCapability) (string, error) {
	audio, ok := model.Capabilities["audio"]
	if !ok || strings.TrimSpace(model.Version) == "" {
		return "", errors.New("音频模型能力不可用")
	}
	data, err := json.Marshal([]any{model.Version, audio})
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(data)
	return hex.EncodeToString(digest[:]), nil
}

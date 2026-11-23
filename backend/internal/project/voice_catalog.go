package project

import (
	"strings"

	"infinite-canvas/backend/internal/model"
)

// BuiltinVoiceProfiles describes the catalog without mutating storage. The
// caller can materialize a selected profile through ListVoiceProfiles on write.
func BuiltinVoiceProfiles() []VoiceProfileSummary {
	profiles := make([]VoiceProfileSummary, 0, len(builtinVoiceNames))
	for _, key := range builtinVoiceNames {
		profiles = append(profiles, VoiceProfileSummary{
			ID: "builtin:" + key, Name: strings.ToUpper(key[:1]) + key[1:], Provider: "openai_compatible", VoiceKey: key,
			Language: "多语言", CompatibleModels: []string{}, Status: "active",
		})
	}
	return profiles
}

func VoiceProfileForOutput(profile model.VoiceProfile) VoiceProfileSummary {
	return voiceProfileSummary(profile)
}

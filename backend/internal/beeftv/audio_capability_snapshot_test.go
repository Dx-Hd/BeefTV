package beeftv

import (
	"encoding/json"
	"testing"
)

func TestManagedAudioCapabilitySnapshot(t *testing.T) {
	capability := MediaCapability{Operations: []string{"synthesize"}, Options: []string{"voice"}, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}
	profile := map[string]any{"model": "speech", "capability": "audio", "mediaCapabilitiesVersion": "v1", "mediaCapabilities": map[string]any{"audio": capability}}
	channel := map[string]any{"id": ChannelID, "enabled": true, "models": []string{"speech"}, "modelProfiles": []any{profile}}
	encode := func(channels ...any) []byte {
		body, err := json.Marshal(map[string]any{"channels": channels})
		if err != nil {
			t.Fatal(err)
		}
		return body
	}
	model, err := ManagedAudioCapability(encode(channel), "speech")
	if err != nil {
		t.Fatal(err)
	}
	hash, err := ManagedAudioCapabilityHash(model)
	if err != nil || len(hash) != 64 {
		t.Fatalf("missing capability hash: %v", err)
	}
	model.Capabilities["audio"] = MediaCapability{Operations: []string{"synthesize"}, MaxOutputs: 1}
	changed, err := ManagedAudioCapabilityHash(model)
	if err != nil || changed == hash {
		t.Fatal("capability change retained its hash")
	}
	for name, body := range map[string][]byte{
		"duplicate channels": encode(channel, channel),
		"disabled":           encode(map[string]any{"id": ChannelID, "enabled": false, "models": []string{"speech"}, "modelProfiles": []any{profile}}),
		"duplicate model":    encode(map[string]any{"id": ChannelID, "models": []string{"speech", "speech"}, "modelProfiles": []any{profile}}),
		"duplicate profile":  encode(map[string]any{"id": ChannelID, "models": []string{"speech"}, "modelProfiles": []any{profile, profile}}),
		"missing version":    encode(map[string]any{"id": ChannelID, "models": []string{"speech"}, "modelProfiles": []any{map[string]any{"model": "speech", "capability": "audio", "mediaCapabilities": map[string]any{"audio": capability}}}}),
	} {
		if _, err := ManagedAudioCapability(body, "speech"); err == nil {
			t.Fatalf("%s accepted", name)
		}
	}
}

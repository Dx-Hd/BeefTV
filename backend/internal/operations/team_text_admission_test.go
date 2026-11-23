package operations

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/modelcatalog"
)

func TestTeamTextModelRequiresExplicitTextProtocolAndStableRevision(t *testing.T) {
	snapshot := modelcatalog.AssistantConfigSnapshot{Revision: 2, Channels: []modelcatalog.AssistantChannel{{ID: "fixture", Enabled: true, Models: []string{"model"}, ModelProfiles: []modelcatalog.AssistantModelProfile{{Model: "model", Capability: "text", Protocol: "chat-completion"}}}}}
	load := func() (modelcatalog.AssistantConfigSnapshot, error) { return snapshot, nil }
	build := func(target GenerationTarget) (map[string]any, error) {
		return map[string]any{"model": "model", "baseUrl": "http://127.0.0.1:1", "apiKey": "fixture-key", "interfaceType": "chat-completion"}, nil
	}
	resolve := func(config generation.Config) (generation.Config, error) { return config, nil }
	config, revision, err := ResolveTeamTextModel("fixture::model", load, build, resolve)
	if err != nil || config.Model != "model" || revision != 2 {
		t.Fatalf("resolve = %+v %d %v", config, revision, err)
	}
	for _, change := range []func(*modelcatalog.AssistantConfigSnapshot){
		func(s *modelcatalog.AssistantConfigSnapshot) { s.Channels[0].Enabled = false },
		func(s *modelcatalog.AssistantConfigSnapshot) { s.Channels[0].ModelProfiles[0].Capability = "image" },
		func(s *modelcatalog.AssistantConfigSnapshot) {
			s.Channels[0].ModelProfiles[0].Protocol = "openai-response"
		},
		func(s *modelcatalog.AssistantConfigSnapshot) { s.Channels[0].Models = nil },
	} {
		value := modelcatalog.AssistantConfigSnapshot{Revision: 2, Channels: []modelcatalog.AssistantChannel{{ID: "fixture", Enabled: true, Models: []string{"model"}, ModelProfiles: []modelcatalog.AssistantModelProfile{{Model: "model", Capability: "text", Protocol: "chat-completion"}}}}}
		change(&value)
		if _, _, err := ResolveTeamTextModel("fixture::model", func() (modelcatalog.AssistantConfigSnapshot, error) { return value, nil }, build, resolve); err == nil {
			t.Fatalf("unsupported snapshot accepted: %+v", value)
		}
	}
	calls := 0
	changed := func() (modelcatalog.AssistantConfigSnapshot, error) {
		calls++
		value := snapshot
		value.Revision += int64(calls - 1)
		return value, nil
	}
	if _, _, err := ResolveTeamTextModel("fixture::model", changed, build, resolve); err == nil {
		t.Fatal("changed model revision accepted")
	}
	if _, _, err := ResolveTeamTextModel("fixture::model", load, build, func(generation.Config) (generation.Config, error) { return generation.Config{}, errors.New("fixture") }); err == nil {
		t.Fatal("failed config resolution accepted")
	}
}

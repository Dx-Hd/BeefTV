package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/operations"
)

func TestTeamMediaQuoteRejectsUncompiledSkillAndCharacterInputs(t *testing.T) {
	for _, scenario := range []struct {
		name, prompt string
		nodes, edges []any
	}{
		{"connected skill", "画面", []any{map[string]any{"id": "skill", "type": "skill"}}, []any{map[string]any{"fromNodeId": "skill", "toNodeId": "target"}}},
		{"skill via config", "画面", []any{map[string]any{"id": "skill", "type": "skill"}, map[string]any{"id": "config", "type": "config"}}, []any{map[string]any{"fromNodeId": "target", "toNodeId": "config"}, map[string]any{"fromNodeId": "skill", "toNodeId": "config"}}},
		{"connected character", "画面", []any{map[string]any{"id": "person", "type": "image", "metadata": map[string]any{"workflowKind": "character"}}}, []any{map[string]any{"fromNodeId": "person", "toNodeId": "target"}}},
		{"explicit character node", "画面 @[node:person]", []any{map[string]any{"id": "person", "type": "image", "metadata": map[string]any{"workflowKind": "character"}}}, nil},
		{"skill token", "画面 @[skill:unapproved]", nil, nil},
		{"unresolved asset token", "画面 @[asset:asset]", nil, nil},
		{"skill alias", "画面 @技能1", nil, nil},
		{"character alias", "画面 @角色1", nil, nil},
		{"character alias with space", "画面 @角色 1", nil, nil},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			document := map[string]any{"nodes": append([]any{map[string]any{"id": "target", "type": "image", "metadata": map[string]any{}}}, scenario.nodes...), "connections": scenario.edges}
			target := operations.GenerationTarget{NodeID: "target", Kind: "image", Prompt: scenario.prompt}
			if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("uncompiled input reached quotation: %v", err)
			}
		})
	}
	for _, field := range []string{"skillIds", "skillVersions", "skillFiles", "skillSnapshot"} {
		t.Run(field, func(t *testing.T) {
			var value any = []any{"synthetic-skill"}
			if field == "skillSnapshot" {
				value = map[string]any{"id": "synthetic-skill"}
			}
			document := map[string]any{"nodes": []any{map[string]any{"id": "target", "type": "image", "metadata": map[string]any{field: value}}}}
			target := operations.GenerationTarget{NodeID: "target", Kind: "image", Prompt: "画面"}
			if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); !errors.Is(err, ErrGenerationMode) {
				t.Fatalf("unsupported skill metadata reached quotation: %v", err)
			}
		})
	}
	document := map[string]any{"nodes": []any{map[string]any{"id": "target", "type": "image", "metadata": map[string]any{}}, map[string]any{"id": "image", "type": "image"}}, "connections": []any{map[string]any{"fromNodeId": "image", "toNodeId": "target"}}}
	target := operations.GenerationTarget{NodeID: "target", Kind: "image", Prompt: "画面 @[node:image]"}
	if _, err := freezeTeamGenerationPrompt(nil, "team", document, &target); err != nil {
		t.Fatalf("ordinary image reference was rejected: %v", err)
	}
}

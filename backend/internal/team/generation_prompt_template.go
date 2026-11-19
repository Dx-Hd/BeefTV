package team

import (
	"crypto/sha256"
	"encoding/hex"
	"strings"

	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/prompts"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

// freezeTeamGenerationPrompt compiles a supported template while the canvas
// and billing decision are read in the same transaction. The compiled prompt,
// not a later lookup of the mutable template, is submitted to the task.
func freezeTeamGenerationPrompt(tx *gorm.DB, teamID string, document map[string]any, target *operations.GenerationTarget, allowLinkedSkills ...bool) (string, error) {
	if err := validateTeamGenerationReferences(document, *target, allowLinkedSkills...); err != nil {
		return "", err
	}
	var metadata map[string]any
	found := false
	for _, value := range arrayValues(document["nodes"]) {
		node, _ := value.(map[string]any)
		if node["id"] != target.NodeID {
			continue
		}
		if found {
			return "", ErrGenerationMode
		}
		found = true
		metadata, _ = node["metadata"].(map[string]any)
	}
	if metadata == nil {
		return "", ErrGenerationMode
	}
	for _, key := range []string{"stylePresetId", "styleProfileJson", "styleExecutionPlan", "portraitTexture"} {
		if value := metadata[key]; value != nil && value != "" && value != false {
			return "", ErrGenerationMode
		}
	}
	for _, key := range []string{"skillIds", "skillVersions", "skillFiles"} {
		if skills := metadata[key]; skills != nil {
			if ids, ok := skills.([]any); !ok || len(ids) != 0 {
				return "", ErrGenerationMode
			}
		}
	}
	if metadata["skillSnapshot"] != nil {
		return "", ErrGenerationMode
	}
	if camera := metadata["cameraControl"]; camera != nil {
		settings, ok := camera.(map[string]any)
		if !ok || (settings["enabled"] != nil && settings["enabled"] != false) {
			return "", ErrGenerationMode
		}
	}
	operation, hasOperation := metadata["promptTemplateOperation"]
	variables, hasVariables := metadata["promptTemplateVariables"]
	if (!hasOperation || operation == nil || operation == "") && (!hasVariables || variables == nil) {
		return "", nil
	}
	if !((target.Kind == "image" && operation == prompts.OperationStoryboardFirstFrame) || (target.Kind == "video" && operation == prompts.OperationStoryboardVideo)) {
		return "", ErrGenerationMode
	}
	fields, ok := variables.(map[string]any)
	if !ok {
		return "", ErrGenerationMode
	}
	values := make(map[string]string, len(fields))
	for key, field := range fields {
		value, ok := field.(string)
		if !ok {
			return "", ErrGenerationMode
		}
		values[key] = value
	}
	// Personal video execution uses the authored video prompt directly.
	if target.Kind == "video" {
		return "", nil
	}
	compiled, err := prompts.New(repository.New(tx)).CompilePrompt(teamID, prompts.OperationStoryboardFirstFrame, values)
	if err != nil {
		return "", err
	}
	if strings.TrimSpace(compiled.Content) == "" {
		return "", ErrGenerationMode
	}
	target.Prompt = compiled.Content
	if err := validateTeamGenerationReferences(document, *target, allowLinkedSkills...); err != nil {
		return "", err
	}
	digest := sha256.Sum256([]byte(compiled.Content))
	return hex.EncodeToString(digest[:]), nil
}

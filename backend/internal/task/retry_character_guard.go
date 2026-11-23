package task

import (
	"encoding/json"
	"strings"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
)

// Character retries must not silently rebuild a different request from the
// current canvas. Resource identities alone cannot prove historical bytes.
func (s *Service) validateCharacterRecreation(original, next *model.Task) error {
	if s.deps.Secrets == nil {
		return unavailable()
	}
	decode := func(task *model.Task) (map[string]any, error) {
		plain, err := s.deps.Secrets.DecryptInputJSON(task.InputJSON)
		if err != nil {
			return nil, err
		}
		var input map[string]any
		decoder := json.NewDecoder(strings.NewReader(plain))
		decoder.UseNumber()
		if !json.Valid([]byte(plain)) || decoder.Decode(&input) != nil || input == nil {
			return nil, kernel.NewAppError(kernel.CodeConflict, "原任务输入无法核对，请重新生成")
		}
		return input, nil
	}
	oldInput, err := decode(original)
	if err != nil {
		return err
	}
	newInput, err := decode(next)
	if err != nil {
		return err
	}
	oldCharacter, oldValid := retryCharacterMetadata(oldInput)
	newCharacter, newValid := retryCharacterMetadata(newInput)
	if !oldValid || !newValid {
		return kernel.NewAppError(kernel.CodeConflict, "角色版本快照不完整，无法安全重建")
	}
	if !oldCharacter && !newCharacter {
		metadata, _ := oldInput["metadata"].(map[string]any)
		versions, recorded := metadata["resolvedCharacterVersions"]
		if (!recorded || versions == nil) && (hasRetryMedia(oldInput) || hasRetryMedia(newInput)) {
			return kernel.NewAppError(kernel.CodeConflict, "原任务缺少角色版本快照，无法核对参考素材")
		}
		return nil
	}
	if !oldCharacter || !newCharacter || original.Prompt != next.Prompt || original.Operation != next.Operation || original.Model != next.Model || original.Provider != next.Provider || original.LogicalModelID != next.LogicalModelID || original.LogicalModelRevisionID != next.LogicalModelRevisionID || original.RouteID != next.RouteID || original.ChannelModelID != next.ChannelModelID {
		return kernel.NewAppError(kernel.CodeConflict, "角色生成请求或模型线路已变化，无法安全重建")
	}
	if hasRetryMedia(oldInput) || hasRetryMedia(newInput) {
		return kernel.NewAppError(kernel.CodeConflict, "原角色任务的参考素材缺少可核对的内容快照，无法安全重建")
	}
	for _, input := range []map[string]any{oldInput, newInput} {
		metadata, _ := input["metadata"].(map[string]any)
		for _, key := range []string{"clientOperationId", "retryOf", "retryOutcome", "retryInputHash", "attemptGroupId", "retry"} {
			delete(metadata, key)
		}
	}
	oldJSON, oldErr := json.Marshal(oldInput)
	newJSON, newErr := json.Marshal(newInput)
	if oldErr != nil || newErr != nil || string(oldJSON) != string(newJSON) {
		return kernel.NewAppError(kernel.CodeConflict, "角色生成请求已变化，无法安全重建")
	}
	return nil
}

func retryCharacterMetadata(input map[string]any) (bool, bool) {
	metadata, ok := input["metadata"].(map[string]any)
	if !ok {
		return false, input["metadata"] == nil
	}
	value, exists := metadata["resolvedCharacterVersions"]
	if !exists || value == nil {
		_, voice := metadata["resolvedCharacterVoiceKey"]
		return false, !voice
	}
	versions, ok := value.([]any)
	if !ok {
		return false, false
	}
	for _, value := range versions {
		version, ok := value.(map[string]any)
		assetID, a := version["assetId"].(string)
		versionID, v := version["versionId"].(string)
		if !ok || !a || !v || strings.TrimSpace(assetID) == "" || strings.TrimSpace(versionID) == "" {
			return false, false
		}
	}
	if len(versions) == 0 {
		_, voice := metadata["resolvedCharacterVoiceKey"]
		return false, !voice
	}
	if input["mode"] == "audio" {
		voice, ok := metadata["resolvedCharacterVoiceKey"].(string)
		if !ok || strings.TrimSpace(voice) == "" {
			return false, false
		}
	}
	return true, true
}

func hasRetryMedia(input map[string]any) bool {
	for _, key := range []string{"referenceImages", "referenceVideos", "referenceAudios"} {
		if value := input[key]; value != nil {
			if items, ok := value.([]any); !ok || len(items) != 0 {
				return true
			}
		}
	}
	return input["mask"] != nil
}

package generation

import (
	"errors"

	"infinite-canvas/backend/internal/model"
)

func TeamVideoFirstFrameInputSnapshot(input Input) (string, error) {
	invalid := errors.New("invalid team video first-frame input")
	first, ok := input.Metadata["videoStartFrameNodeId"].(string)
	if input.Mode != "video" || !ok || first == "" || input.Metadata["videoEditOperation"] != "image_to_video" || input.Mask != nil {
		return "", invalid
	}
	for _, key := range []string{"videoEndFrameNodeId", "videoMiddleFrameNodeId", "videoMiddleFrameTime", "videoReferenceOrder", "videoH3Options", "videoOperation", "providerOptions"} {
		if input.Metadata[key] != nil {
			return "", invalid
		}
	}
	plan, err := TeamVideoFrameInputPlan(input)
	if err != nil || plan.FrameRoles != "first" {
		return "", invalid
	}
	references, err := teamVideoFrameSources(input)
	if err != nil {
		return "", invalid
	}
	return model.TeamVideoFirstFrameSnapshot(first, references)
}

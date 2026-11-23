package generation

import (
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
)

func TestTeamManagedFrameGuardBindsEmittedReferences(t *testing.T) {
	db, guard, ctx, config, request, initialRefs := managedVideoPricingFixture(t)
	var task model.Task
	if err := db.First(&task, "id = ?", "task").Error; err != nil {
		t.Fatal(err)
	}
	var input Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
		t.Fatal(err)
	}
	input.ReferenceImages[0].ID, input.ReferenceImages[1].ID = "image-a", "image-b"
	input.ReferenceVideos[0].ID, input.ReferenceAudios[0].ID = "video-a", "audio-a"
	input.Metadata["videoEditOperation"] = "image_to_video"
	input.Metadata["videoStartFrameNodeId"], input.Metadata["videoEndFrameNodeId"], input.Metadata["videoMiddleFrameNodeId"] = "image-a", "image-a", "image-b"
	input.Metadata["videoMiddleFrameTime"] = 1.5
	input.Metadata["videoReferenceOrder"] = []string{"video-a", "image-a", "image-b", "audio-a"}
	encoded, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Update("input_json", string(encoded)).Error; err != nil {
		t.Fatal(err)
	}
	plan, err := TeamVideoFrameInputPlan(input)
	if err != nil {
		t.Fatal(err)
	}
	snapshot, _ := plan.Snapshot()
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", snapshot).Error; err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := db.First(&charge, "id = ?", "charge").Error; err != nil {
		t.Fatal(err)
	}
	refs := []beeftv.LocalMediaReference{initialRefs[2], initialRefs[0], initialRefs[0], initialRefs[1], initialRefs[3]}
	refs[1].Role, refs[2].Role, refs[3].Role = "first_frame", "last_frame", "middle_frame"
	request.Operation = "image_to_video"
	request.Options["middle_frame_time"] = 1.5
	if err := guard.checkManagedFramedVideo(ctx, config, request, refs, &charge); err != nil {
		t.Fatalf("valid frame request rejected: %v", err)
	}
	for name, mutate := range map[string]func(*beeftv.MediaRequest, []beeftv.LocalMediaReference){
		"changed operation": func(r *beeftv.MediaRequest, _ []beeftv.LocalMediaReference) { r.Operation = "reference_to_video" },
		"changed time":      func(r *beeftv.MediaRequest, _ []beeftv.LocalMediaReference) { r.Options["middle_frame_time"] = 1.6 },
		"missing time":      func(r *beeftv.MediaRequest, _ []beeftv.LocalMediaReference) { delete(r.Options, "middle_frame_time") },
		"changed role":      func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) { refs[2].Role = "reference" },
		"changed order":     func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) { refs[0], refs[1] = refs[1], refs[0] },
		"changed source": func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) {
			refs[2].StorageKey = refs[3].StorageKey
		},
	} {
		t.Run(name, func(t *testing.T) {
			changed := request
			changed.Options = make(map[string]any, len(request.Options))
			for key, value := range request.Options {
				changed.Options[key] = value
			}
			changedRefs := append([]beeftv.LocalMediaReference(nil), refs...)
			mutate(&changed, changedRefs)
			if err := guard.checkManagedFramedVideo(ctx, config, changed, changedRefs, &charge); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed frame request accepted: %v", err)
			}
		})
	}
	input.Metadata["videoMiddleFrameTime"] = 1.6
	encoded, _ = json.Marshal(input)
	if err := db.Model(&task).Update("input_json", string(encoded)).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedFramedVideo(ctx, config, request, refs, &charge); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed admitted frame accepted: %v", err)
	}
}

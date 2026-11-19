package generation

import (
	"encoding/json"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
)

func TestTeamManagedFirstFrameGuardBindsAdmittedResourcesAndRole(t *testing.T) {
	db, guard, ctx, config, request, refs := managedVideoPricingFixture(t)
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
	input.Metadata["videoStartFrameNodeId"] = "image-b"
	encoded, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Update("input_json", string(encoded)).Error; err != nil {
		t.Fatal(err)
	}
	snapshot, err := TeamVideoFirstFrameInputSnapshot(input)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("media_reference_snapshot", snapshot).Error; err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := db.First(&charge, "id = ?", "charge").Error; err != nil {
		t.Fatal(err)
	}
	request.Operation = "image_to_video"
	refs[1].Role = "first_frame"
	if err := guard.checkManagedFramedVideo(ctx, config, request, refs, &charge); err != nil {
		t.Fatalf("valid first-frame request: %v", err)
	}
	for name, mutate := range map[string]func(*beeftv.MediaRequest, []beeftv.LocalMediaReference) []beeftv.LocalMediaReference{
		"ordinary reference operation": func(r *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			r.Operation = "reference_to_video"
			return refs
		},
		"ordinary image role": func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[1].Role = "reference"
			return refs
		},
		"different first frame": func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0].Role, refs[1].Role = "first_frame", "reference"
			return refs
		},
		"reordered images": func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[0], refs[1] = refs[1], refs[0]
			return refs
		},
		"resource replacement": func(_ *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			refs[1].StorageKey = "resource:image1"
			return refs
		},
		"missing audio option": func(r *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			delete(r.Options, "generate_audio")
			return refs
		},
		"unexpected option": func(r *beeftv.MediaRequest, refs []beeftv.LocalMediaReference) []beeftv.LocalMediaReference {
			r.Options["seed"] = 1
			return refs
		},
	} {
		t.Run(name, func(t *testing.T) {
			changed := request
			changed.Options = make(map[string]any, len(request.Options))
			for key, value := range request.Options {
				changed.Options[key] = value
			}
			changedRefs := mutate(&changed, append([]beeftv.LocalMediaReference(nil), refs...))
			if err := guard.checkManagedFramedVideo(ctx, config, changed, changedRefs, &charge); !errors.Is(err, errTeamPricingMismatch) {
				t.Fatalf("changed request accepted: %v", err)
			}
		})
	}
	input.Metadata["videoStartFrameNodeId"] = "image-a"
	encoded, _ = json.Marshal(input)
	if err := db.Model(&task).Update("input_json", string(encoded)).Error; err != nil {
		t.Fatal(err)
	}
	if err := guard.checkManagedFramedVideo(ctx, config, request, refs, &charge); !errors.Is(err, errTeamPricingMismatch) {
		t.Fatalf("changed admitted first frame accepted: %v", err)
	}
}

func TestTeamVideoFirstFrameInputSnapshotRejectsUnfrozenInputs(t *testing.T) {
	input := Input{Mode: "video", Metadata: map[string]any{"videoEditOperation": "image_to_video", "videoStartFrameNodeId": "frame"}, ReferenceImages: []Media{{ID: "frame", StorageKey: "resource:frame"}}}
	if _, err := TeamVideoFirstFrameInputSnapshot(input); err != nil {
		t.Fatal(err)
	}
	for name, mutate := range map[string]func(*Input){
		"reference operation": func(v *Input) { v.Metadata["videoEditOperation"] = "reference_to_video" },
		"tail frame":          func(v *Input) { v.Metadata["videoEndFrameNodeId"] = "frame" },
		"custom order":        func(v *Input) { v.Metadata["videoReferenceOrder"] = []string{"frame"} },
		"remote image":        func(v *Input) { v.ReferenceImages[0].URL = "https://fixture.invalid/image" },
		"inline image":        func(v *Input) { v.ReferenceImages[0].DataURL = "data:image/png;base64,AA==" },
		"missing frame":       func(v *Input) { v.Metadata["videoStartFrameNodeId"] = "missing" },
	} {
		t.Run(name, func(t *testing.T) {
			changed := input
			changed.Metadata = map[string]any{}
			for key, value := range input.Metadata {
				changed.Metadata[key] = value
			}
			changed.ReferenceImages = append([]Media(nil), input.ReferenceImages...)
			mutate(&changed)
			if _, err := TeamVideoFirstFrameInputSnapshot(changed); err == nil {
				t.Fatal("unfrozen input accepted")
			}
		})
	}
}

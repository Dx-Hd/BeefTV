package generation

import (
	"math"
	"reflect"
	"testing"
)

func framePlanFixture() Input {
	return Input{
		Mode: "video",
		Metadata: map[string]any{
			"videoEditOperation":     "image_to_video",
			"videoStartFrameNodeId":  "image-a",
			"videoEndFrameNodeId":    "image-a",
			"videoMiddleFrameNodeId": "image-b",
			"videoMiddleFrameTime":   1.5,
			"videoReferenceOrder":    []any{"video-c", "image-a", "image-b"},
		},
		ReferenceImages: []Media{{ID: "image-a", StorageKey: "resource:first"}, {ID: "image-b", StorageKey: "resource:middle"}},
		ReferenceVideos: []Media{{ID: "video-c", StorageKey: "resource:video"}},
	}
}

func TestTeamVideoFramePlanFreezesEmittedRolesAndOrder(t *testing.T) {
	input := framePlanFixture()
	plan, err := TeamVideoFrameInputPlan(input)
	if err != nil {
		t.Fatal(err)
	}
	want := []TeamVideoFrameItem{
		{NodeID: "video-c", Kind: "video", StorageKey: "resource:video", Role: "reference"},
		{NodeID: "image-a", Kind: "image", StorageKey: "resource:first", Role: "first_frame"},
		{NodeID: "image-a", Kind: "image", StorageKey: "resource:first", Role: "last_frame"},
		{NodeID: "image-b", Kind: "image", StorageKey: "resource:middle", Role: "middle_frame"},
	}
	if plan.Operation != "image_to_video" || plan.FrameRoles != "first,last,middle" || plan.MiddleFrameTime == nil || *plan.MiddleFrameTime != 1.5 || !reflect.DeepEqual(plan.References, want) {
		t.Fatalf("unexpected frame plan: %+v", plan)
	}
	original, err := plan.Snapshot()
	if err != nil {
		t.Fatal(err)
	}
	for name, change := range map[string]func(*Input){
		"order":      func(v *Input) { v.Metadata["videoReferenceOrder"] = []any{"image-a", "video-c", "image-b"} },
		"frame role": func(v *Input) { v.Metadata["videoEndFrameNodeId"] = "image-b" },
		"frame time": func(v *Input) { v.Metadata["videoMiddleFrameTime"] = 1.6 },
		"resource":   func(v *Input) { v.ReferenceImages[0].StorageKey = "resource:replacement" },
		"operation":  func(v *Input) { v.Metadata["videoEditOperation"] = "reference_to_video" },
	} {
		t.Run(name, func(t *testing.T) {
			changed := framePlanFixture()
			change(&changed)
			plan, err := TeamVideoFrameInputPlan(changed)
			if err != nil {
				t.Fatal(err)
			}
			snapshot, err := plan.Snapshot()
			if err != nil || snapshot == original {
				t.Fatalf("%s did not change the frozen plan: %v", name, err)
			}
		})
	}
}

func TestTeamVideoReferencePlanFreezesOrderWithoutFrames(t *testing.T) {
	input := Input{Mode: "video", Metadata: map[string]any{"videoEditOperation": "reference_to_video", "videoReferenceOrder": []any{"video", "second", "first"}}, ReferenceImages: []Media{{ID: "first", StorageKey: "resource:first"}, {ID: "second", StorageKey: "resource:second"}}, ReferenceVideos: []Media{{ID: "video", StorageKey: "resource:video"}}}
	plan, err := TeamVideoFrameInputPlan(input)
	if err != nil || plan.Operation != "reference_to_video" || plan.FrameRoles != "" || !reflect.DeepEqual(plan.References, []TeamVideoFrameItem{{NodeID: "video", Kind: "video", StorageKey: "resource:video", Role: "reference"}, {NodeID: "second", Kind: "image", StorageKey: "resource:second", Role: "reference"}, {NodeID: "first", Kind: "image", StorageKey: "resource:first", Role: "reference"}}) {
		t.Fatalf("ordered references were not frozen: %+v %v", plan, err)
	}
	original, _ := plan.Snapshot()
	input.Metadata["videoReferenceOrder"] = []any{"first", "video", "second"}
	changed, err := TeamVideoFrameInputPlan(input)
	updated, _ := changed.Snapshot()
	if err != nil || updated == original {
		t.Fatalf("changed order did not change snapshot: %+v %v", changed, err)
	}
	input.ReferenceImages, input.ReferenceVideos = nil, nil
	delete(input.Metadata, "videoReferenceOrder")
	if _, err := TeamVideoFrameInputPlan(input); err == nil {
		t.Fatal("reference operation without references accepted")
	}
	input.ReferenceImages = []Media{{ID: "first", StorageKey: "resource:first"}}
	input.Metadata["videoEditOperation"] = "image_to_video"
	if _, err := TeamVideoFrameInputPlan(input); err == nil {
		t.Fatal("image-to-video operation without a frame accepted")
	}
}

func TestTeamVideoFramePlanRejectsUnboundControls(t *testing.T) {
	for name, change := range map[string]func(*Input){
		"missing frame":      func(v *Input) { v.Metadata["videoStartFrameNodeId"] = "missing" },
		"non-image frame":    func(v *Input) { v.Metadata["videoEndFrameNodeId"] = "video-c" },
		"bad frame type":     func(v *Input) { v.Metadata["videoEndFrameNodeId"] = []any{"image-a"} },
		"unknown order":      func(v *Input) { v.Metadata["videoReferenceOrder"] = []any{"unknown"} },
		"duplicate order":    func(v *Input) { v.Metadata["videoReferenceOrder"] = []any{"image-a", "image-a"} },
		"invalid order item": func(v *Input) { v.Metadata["videoReferenceOrder"] = []any{"image-a", 3} },
		"non-finite time":    func(v *Input) { v.Metadata["videoMiddleFrameTime"] = math.NaN() },
		"missing time":       func(v *Input) { delete(v.Metadata, "videoMiddleFrameTime") },
		"zero time":          func(v *Input) { v.Metadata["videoMiddleFrameTime"] = float64(0) },
		"time without frame": func(v *Input) { delete(v.Metadata, "videoMiddleFrameNodeId") },
		"remote image":       func(v *Input) { v.ReferenceImages[0].URL = "https://fixture.invalid/image" },
		"duplicate node":     func(v *Input) { v.ReferenceImages[1].ID = "image-a" },
		"unsupported option": func(v *Input) { v.Metadata["providerOptions"] = map[string]any{"seed": 3} },
	} {
		t.Run(name, func(t *testing.T) {
			input := framePlanFixture()
			change(&input)
			if _, err := TeamVideoFrameInputPlan(input); err == nil {
				t.Fatal("unbound control accepted")
			}
		})
	}
}

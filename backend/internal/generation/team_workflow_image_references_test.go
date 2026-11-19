package generation

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestTeamWorkflowManagedImageRechecksEveryReferenceBeforeSend(t *testing.T) {
	for _, testCase := range []struct {
		name    string
		version int
		changed string
	}{{"v2 first", 2, "first"}, {"v2 second", 2, "second"}, {"v3 first", 3, "first"}, {"v3 second", 3, "second"}} {
		t.Run(testCase.name, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}, &model.RouteAttempt{}, &model.ApiCallLog{}); err != nil {
				t.Fatal(err)
			}
			fingerprints := map[string]string{}
			for _, id := range []string{"first", "second"} {
				var resource model.Resource
				if err := f.db.First(&resource, "id = ?", id).Error; err != nil {
					t.Fatal(err)
				}
				digest := sha256.Sum256(f.resources.data[id])
				var err error
				fingerprints[id], err = TeamWorkflowResourceFingerprint(resource, digest)
				if err != nil {
					t.Fatal(err)
				}
			}
			operation := "team-workflow-chain:multi"
			f.input.Mask = nil
			f.input.Config.TransparentBackground = "false"
			f.config.TransparentBackground = "false"
			delete(f.request.Options, "background")
			delete(f.request.Options, "output_format")
			raw, _ := json.Marshal(f.input)
			if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", string(raw)).Error; err != nil {
				t.Fatal(err)
			}
			snapshot := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:first"}, {StorageKey: "resource:second"}}}
			if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"operation_id": operation, "has_mask": false, "transparent_background": false, "media_reference_snapshot": snapshot.Snapshot()}).Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.Create(&model.TeamCanvasWorkflowRun{ID: "run", TeamID: "team", MemberID: "member", CanvasID: "canvas", StepOperationID: operation}).Error; err != nil {
				t.Fatal(err)
			}
			frozen := workflowImageFrozenReferences{Version: testCase.version, Parent: "first", Parents: []string{"first", "second"}, References: []workflowImageReference{
				{NodeID: "first", CanvasID: "first-node", ResourceID: "first", Fingerprint: fingerprints["first"]},
				{NodeID: "second", CanvasID: "second-node", ResourceID: "second", Fingerprint: fingerprints["second"]},
			}}
			nodeJSON, _ := json.Marshal(frozen)
			steps := []model.TeamCanvasWorkflowRunStep{
				{ID: "first-step", TeamID: "team", RunID: "run", Sequence: 0, NodeID: "first", CanvasNodeID: "first-node", StepOperationID: "first-operation", Status: "succeeded", ResourceID: "first", ResourceFingerprint: fingerprints["first"]},
				{ID: "second-step", TeamID: "team", RunID: "run", Sequence: 1, NodeID: "second", CanvasNodeID: "second-node", StepOperationID: "second-operation", Status: "succeeded", ResourceID: "second", ResourceFingerprint: fingerprints["second"]},
				{ID: "current-step", TeamID: "team", RunID: "run", Sequence: 2, NodeID: "current", NodeJSON: string(nodeJSON), CanvasNodeID: "node", PreviousCanvasNodeID: "first-node", StepOperationID: operation, Status: "running", ReferenceResourceID: "first", ReferenceFingerprint: fingerprints["first"]},
			}
			if err := f.db.Create(&steps).Error; err != nil {
				t.Fatal(err)
			}
			validated := &teamManagedImageReferences{}
			ctx := context.WithValue(f.ctx, teamManagedImageReferencesKey{}, validated)
			if err := f.guard.checkManagedImage(ctx, f.config, f.request, f.refs[:2]); err != nil || validated.revalidate == nil {
				t.Fatalf("matching references rejected: %v", err)
			}
			f.resources.change[testCase.changed] = fixturePNG(t, 4, 4)
			if err := validated.revalidate(ctx); err == nil {
				t.Fatalf("changed %s reference reached the send boundary", testCase.changed)
			}
		})
	}
}

func TestTeamWorkflowTextGraphPreservesReferenceProofOrder(t *testing.T) {
	fingerprint := strings.Repeat("a", 64)
	frozen := workflowImageFrozenReferences{Version: 3, Parent: "first", Parents: []string{"first", "second"}, References: []workflowImageReference{
		{NodeID: "first", CanvasID: "first-node", ResourceID: "first-resource", Fingerprint: fingerprint},
		{NodeID: "second", CanvasID: "second-node", ResourceID: "second-resource", Fingerprint: fingerprint},
	}}
	step := model.TeamCanvasWorkflowRunStep{PreviousCanvasNodeID: "first-node", ReferenceResourceID: "first-resource", ReferenceFingerprint: fingerprint}
	check := func(value workflowImageFrozenReferences, keys []string, want bool) {
		t.Helper()
		raw, err := json.Marshal(value)
		if err != nil {
			t.Fatal(err)
		}
		step.NodeJSON = string(raw)
		if got := matchWorkflowImageReferences(&step, keys) == nil; got != want {
			t.Fatalf("proof accepted=%v, want %v", got, want)
		}
	}
	keys := []string{"resource:first-resource", "resource:second-resource"}
	check(frozen, keys, true)
	check(frozen, []string{keys[1], keys[0]}, false)
	tampered := frozen
	tampered.Version = 4
	check(tampered, keys, false)
	tampered = frozen
	tampered.Parents = []string{"second", "first"}
	check(tampered, keys, false)
	tampered = frozen
	tampered.References = append([]workflowImageReference{}, frozen.References...)
	tampered.References[1].Fingerprint = "changed"
	check(tampered, keys, false)
}

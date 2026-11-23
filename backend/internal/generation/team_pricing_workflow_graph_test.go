package generation

import (
	"crypto/sha256"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestTeamWorkflowGraphReferenceRequiresFrozenParent(t *testing.T) {
	for _, scenario := range []struct {
		name       string
		nodeJSON   string
		previousID string
		duplicate  bool
		want       bool
	}{
		{"nonadjacent graph parent", `{"workflowGraphVersion":1,"parentNodeId":"first"}`, "first-node", false, true},
		{"wrong frozen parent", `{"workflowGraphVersion":1,"parentNodeId":"independent"}`, "first-node", false, false},
		{"wrong canvas parent", `{"workflowGraphVersion":1,"parentNodeId":"first"}`, "independent-node", false, false},
		{"ambiguous canvas parent", `{"workflowGraphVersion":1,"parentNodeId":"first"}`, "first-node", true, false},
		{"legacy requires adjacent parent", `{}`, "first-node", false, false},
		{"unknown graph version", `{"workflowGraphVersion":2,"parentNodeId":"first"}`, "first-node", false, false},
	} {
		t.Run(scenario.name, func(t *testing.T) {
			f := managedImagePricingFixture(t)
			if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}, &model.RouteAttempt{}, &model.ApiCallLog{}); err != nil {
				t.Fatal(err)
			}
			var resource model.Resource
			if err := f.db.First(&resource, "id = ?", "first").Error; err != nil {
				t.Fatal(err)
			}
			content := sha256.Sum256(f.resources.data["first"])
			fingerprint, err := TeamWorkflowResourceFingerprint(resource, content)
			if err != nil {
				t.Fatal(err)
			}
			operation := "team-workflow-chain:fixture"
			if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Updates(map[string]any{"operation_id": operation, "has_mask": false}).Error; err != nil {
				t.Fatal(err)
			}
			var charge model.TeamGenerationCharge
			if err := f.db.First(&charge, "id = ?", "charge").Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.Create(&model.TeamCanvasWorkflowRun{ID: "run", TeamID: "team", MemberID: "member", CanvasID: "canvas", StepOperationID: operation}).Error; err != nil {
				t.Fatal(err)
			}
			steps := []model.TeamCanvasWorkflowRunStep{
				{ID: "first-step", TeamID: "team", RunID: "run", Sequence: 0, NodeID: "first", CanvasNodeID: "first-node", StepOperationID: "first-operation", Status: "succeeded", ResourceID: "first", ResourceFingerprint: fingerprint},
				{ID: "independent-step", TeamID: "team", RunID: "run", Sequence: 1, NodeID: "independent", CanvasNodeID: "independent-node", StepOperationID: "independent-operation", Status: "succeeded", ResourceID: "first", ResourceFingerprint: fingerprint},
				{ID: "current-step", TeamID: "team", RunID: "run", Sequence: 2, NodeID: "current", NodeJSON: scenario.nodeJSON, CanvasNodeID: "node", PreviousCanvasNodeID: scenario.previousID, StepOperationID: operation, Status: "running", ReferenceResourceID: "first", ReferenceFingerprint: fingerprint},
			}
			if scenario.duplicate {
				steps[1].CanvasNodeID = "first-node"
			}
			if err := f.db.Create(&steps).Error; err != nil {
				t.Fatal(err)
			}
			err = f.guard.checkWorkflowImageReference(f.ctx, &charge, "resource:first", content)
			if (err == nil) != scenario.want {
				t.Fatalf("reference check: %v, want accepted=%v", err, scenario.want)
			}
		})
	}
}

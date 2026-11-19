package taskdelivery

import (
	"testing"

	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
)

func TestFailedTaskOutputBlocksRegenerationInProjection(t *testing.T) {
	task := model.Task{Type: "canvas_image", Status: model.TaskStatusFailed}
	outputs := []localtask.CanonicalOutput{{MediaType: "image", ProviderArtifactRef: "https://example.invalid/image"}}
	got := ProjectWithFacts(task, outputs, nil, false, localtask.OutcomeFacts{RequestNotSent: true})
	if got.Outcome.Phase != "retrievable" || got.Outcome.Regenerate != "blocked" {
		t.Fatalf("persisted output did not block regeneration: %+v", got.Outcome)
	}
	task.ResultJSON = "{"
	got = ProjectWithFacts(task, nil, nil, false, localtask.OutcomeFacts{RequestNotSent: true})
	if got.Outcome.Reason != "evidence_unavailable" || got.Outcome.Regenerate != "blocked" {
		t.Fatalf("invalid result did not block regeneration: %+v", got.Outcome)
	}
}

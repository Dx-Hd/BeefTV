package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestTeamWorkflowRetryOnlyFailedStep(t *testing.T) {
	for _, single := range []bool{false, true} {
		name := "third-of-three"
		if single {
			name = "single"
		}
		t.Run(name, func(t *testing.T) {
			var f workflowRunFixture
			if single {
				f = newWorkflowRunFixture(t)
				if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "retry-fixture", 40, "test"); err != nil {
					t.Fatal(err)
				}
			} else {
				f = threeStepWorkflowFixture(t)
			}
			run := f.start(t)
			var err error
			previous := ""
			for !single && run.StepIndex < 2 {
				confirm := workflowChainConfirmation(t, f, run, previous)
				run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirm, f.generation)
				if err != nil {
					t.Fatal(err)
				}
				previous = run.CanvasNodeID
				run, _ = deliverWorkflowChainStep(t, f, run)
				run, err = f.workspace.PrepareNextTeamWorkflowStep(f.token, run.ID, run.StepOperationID)
				if err != nil {
					t.Fatal(err)
				}
			}
			confirm := workflowChainConfirmation(t, f, run, previous)
			run, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirm, f.generation)
			if err != nil {
				t.Fatal(err)
			}
			original := run
			count := f.count(t, &model.Task{})
			if _, err := f.workspace.PrepareRetryTeamWorkflowStep(f.token, run.ID, run.TaskID, f.generation); err == nil {
				t.Fatal("running task retried")
			}
			if err := f.db.Model(&model.Task{}).Where("id = ?", run.TaskID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": taskruntime.StageRequestNotSent}).Error; err != nil {
				t.Fatal(err)
			}
			run, err = f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
			if err != nil || !run.CanRetryStep {
				t.Fatalf("original retry availability: %+v %v", run, err)
			}
			for _, token := range []string{f.viewer, f.other} {
				if _, err := f.workspace.PrepareRetryTeamWorkflowStep(token, run.ID, run.TaskID, f.generation); !errors.Is(err, ErrForbidden) {
					t.Fatalf("wrong owner: %v", err)
				}
			}
			run, err = f.workspace.PrepareRetryTeamWorkflowStep(f.token, run.ID, original.TaskID, f.generation)
			if err != nil || run.Status != "waiting_confirmation" || run.StepIndex != original.StepIndex || run.StepOperationID == "" || run.TaskID != "" {
				t.Fatalf("prepare: %+v %v", run, err)
			}
			again, err := f.workspace.PrepareRetryTeamWorkflowStep(f.token, run.ID, original.TaskID, f.generation)
			if err != nil || again.StepOperationID != run.StepOperationID || f.count(t, &model.Task{}) != count || f.count(t, &model.TeamGenerationCharge{}) != count {
				t.Fatalf("replayed prepare: %+v %v", again, err)
			}
			if _, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirm, f.generation); err == nil {
				t.Fatal("stale confirmation accepted")
			}
			retry := workflowChainConfirmation(t, f, run, previous)
			// A provider receipt arriving after preparation must still block the new charge.
			setReceipt := func(value string) {
				t.Helper()
				if err := f.db.Model(&model.Task{}).Where("id = ?", original.TaskID).Update("provider_request_id", value).Error; err != nil {
					t.Fatal(err)
				}
			}
			setReceipt("pending-provider-result")
			if _, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, retry, f.generation); err == nil || f.count(t, &model.TeamGenerationCharge{}) != count {
				t.Fatal("unresolved original purchased again")
			}
			setReceipt("")
			result, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, retry, f.generation)
			if err != nil || result.TaskID == "" || result.TaskID == original.TaskID {
				t.Fatalf("resubmit: %+v %v", result, err)
			}
			result, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, retry, f.generation)
			if err != nil || f.count(t, &model.Task{}) != count+1 || f.count(t, &model.TeamGenerationCharge{}) != count+1 {
				t.Fatalf("duplicate confirmation: %+v %v", result, err)
			}
			for i := 0; i < original.StepIndex; i++ {
				if result.Steps[i].TaskID != original.Steps[i].TaskID || result.Steps[i].ResourceID != original.Steps[i].ResourceID {
					t.Fatalf("replaced earlier result: %+v", result.Steps[i])
				}
			}
		})
	}
}

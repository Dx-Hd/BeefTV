package team

import (
	"bytes"
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func TestTeamWorkflowConfirmationRollsBackWithTaskAndReservation(t *testing.T) {
	for _, chain := range []bool{false, true} {
		name := "single"
		if chain {
			name = "chain"
		}
		t.Run(name, func(t *testing.T) {
			var f workflowRunFixture
			if chain {
				f = newWorkflowChainFixture(t)
			} else {
				f = newWorkflowRunFixture(t)
			}
			run := f.start(t)
			var confirmation TeamWorkflowConfirmation
			if chain {
				confirmation = workflowChainConfirmation(t, f, run, "")
			} else {
				confirmation = f.quote(t, run)
			}
			if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-atomic-run", 20, ""); err != nil {
				t.Fatal(err)
			}
			initialAccount, err := f.service.PointAccount(f.team.ID, f.owner)
			if err != nil {
				t.Fatal(err)
			}
			before, err := f.app.CanvasService().UserCanvasProject(f.team.ID, f.request.CanvasID)
			if err != nil {
				t.Fatal(err)
			}
			forced := errors.New("synthetic workflow state write failure")
			modelName := "TeamCanvasWorkflowRun"
			if chain {
				modelName = "TeamCanvasWorkflowRunStep"
			}
			const callback = "fixture:fail-workflow-state-write"
			if err := f.db.Callback().Update().Before("gorm:update").Register(callback, func(tx *gorm.DB) {
				updates, ok := tx.Statement.Dest.(map[string]any)
				if ok && tx.Statement.Schema != nil && tx.Statement.Schema.Name == modelName && updates["status"] == "submitting" {
					tx.AddError(forced)
				}
			}); err != nil {
				t.Fatal(err)
			}
			_, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			if !errors.Is(err, forced) {
				t.Fatalf("expected forced transaction failure, got %v", err)
			}
			if err := f.db.Callback().Update().Remove(callback); err != nil {
				t.Fatal(err)
			}
			var stored model.TeamCanvasWorkflowRun
			if err := f.db.First(&stored, "id = ?", run.ID).Error; err != nil {
				t.Fatal(err)
			}
			if stored.Status != "waiting_confirmation" || f.count(t, &model.TeamGenerationCharge{}) != 0 || f.count(t, &model.Task{}) != 0 {
				t.Fatalf("partial admission survived rollback: %+v", stored)
			}
			if chain {
				var step model.TeamCanvasWorkflowRunStep
				if err := f.db.Where("run_id = ? AND sequence = 0", run.ID).First(&step).Error; err != nil || step.Status != "waiting_confirmation" {
					t.Fatalf("step did not roll back: %+v %v", step, err)
				}
			}
			var reservations int64
			if err := f.db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", f.team.ID, "reserve").Count(&reservations).Error; err != nil || reservations != 0 {
				t.Fatalf("reservation survived rollback: %d %v", reservations, err)
			}
			account, err := f.service.PointAccount(f.team.ID, f.owner)
			if err != nil || account.Account.Balance != initialAccount.Account.Balance {
				t.Fatalf("balance after rollback: %+v %v", account.Account, err)
			}
			after, err := f.app.CanvasService().UserCanvasProject(f.team.ID, f.request.CanvasID)
			if err != nil || !bytes.Equal(before, after) {
				t.Fatalf("canvas changed during rolled back admission: %v", err)
			}
			result, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
			if err != nil || result.Status != "running" || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
				t.Fatalf("confirmed original operation did not recover: %+v %v", result, err)
			}
		})
	}
}

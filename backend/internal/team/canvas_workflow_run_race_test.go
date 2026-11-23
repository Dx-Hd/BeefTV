package team

import (
	"context"
	"errors"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func TestTeamWorkflowChangedPricingOrCancellationBeforeAdmission(t *testing.T) {
	for _, chain := range []bool{false, true} {
		for _, change := range []string{"pricing", "cancel"} {
			name := "single/" + change
			if chain {
				name = "chain/" + change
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
				if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-race-run", 20, ""); err != nil {
					t.Fatal(err)
				}
				account, err := f.service.PointAccount(f.team.ID, f.owner)
				if err != nil {
					t.Fatal(err)
				}
				var row model.TeamCanvasWorkflowRun
				if err := f.db.First(&row, "id = ?", run.ID).Error; err != nil {
					t.Fatal(err)
				}
				if change == "pricing" {
					if err := f.db.Where("key = ?", "generation_image_point_rates").Delete(&model.SystemSetting{}).Error; err != nil {
						t.Fatal(err)
					}
				} else if _, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation); err != nil {
					t.Fatal(err)
				}
				request := GenerationRequest{OperationID: row.StepOperationID, CanvasID: row.CanvasID, NodeID: row.CanvasNodeID, CanvasRevision: row.CanvasRevision, ConfigRevision: confirmation.ConfigRevision, RateRevision: confirmation.RateRevision}
				if chain {
					err = f.workspace.submitWorkflowChainStep(f.generation, f.token, row, confirmation, request)
				} else {
					_, _, err = f.generation.submit(f.token, request, func(tx *gorm.DB, charge model.TeamGenerationCharge) error {
						return acceptWorkflowConfirmation(tx, row, confirmation, charge)
					})
				}
				if change == "pricing" && !errors.Is(err, ErrGenerationPricing) {
					t.Fatalf("removed pricing was accepted: %v", err)
				}
				if change == "cancel" && err == nil {
					t.Fatal("cancelled operation was admitted")
				}
				if f.count(t, &model.TeamGenerationCharge{}) != 0 || f.count(t, &model.Task{}) != 0 {
					t.Fatal("rejected admission created a task or charge")
				}
				current, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
				if err != nil {
					t.Fatal(err)
				}
				expected := "waiting_confirmation"
				if change == "cancel" {
					expected = "cancelled"
				}
				if current.Status != expected {
					t.Fatalf("operation left in %s, expected %s", current.Status, expected)
				}
				balance, err := f.service.PointAccount(f.team.ID, f.owner)
				if err != nil || balance.Account.Balance != account.Account.Balance {
					t.Fatalf("rejected admission changed balance: %d %v", balance.Account.Balance, err)
				}
			})
		}
	}
}

func TestTeamWorkflowConfirmationAndCancellationInterleave(t *testing.T) {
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
			if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-interleave-run", 20, ""); err != nil {
				t.Fatal(err)
			}
			reached := make(chan struct{})
			release := make(chan struct{})
			var reachedOnce, releaseOnce sync.Once
			defer releaseOnce.Do(func() { close(release) })
			const callback = "fixture:pause-workflow-commit"
			if err := f.db.Callback().Update().Before("gorm:update").Register(callback, func(tx *gorm.DB) {
				updates, ok := tx.Statement.Dest.(map[string]any)
				if ok && tx.Statement.Schema != nil && tx.Statement.Schema.Name == "TeamCanvasWorkflowRun" && updates["status"] == "submitting" {
					reachedOnce.Do(func() { close(reached) })
					<-release
				}
			}); err != nil {
				t.Fatal(err)
			}
			confirmResult := make(chan error, 1)
			go func() {
				_, err := f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
				confirmResult <- err
			}()
			select {
			case <-reached:
			case <-time.After(15 * time.Second):
				t.Fatal("confirmation did not reach its transaction boundary")
			}
			cancelStarted := make(chan struct{})
			cancelResult := make(chan error, 1)
			go func() {
				close(cancelStarted)
				_, err := f.workspace.CancelTeamWorkflowRun(context.Background(), f.token, run.ID, f.generation)
				cancelResult <- err
			}()
			<-cancelStarted
			releaseOnce.Do(func() { close(release) })
			for _, result := range []<-chan error{confirmResult, cancelResult} {
				select {
				case err := <-result:
					if err != nil {
						t.Fatalf("interleaved operation failed: %v", err)
					}
				case <-time.After(15 * time.Second):
					t.Fatal("interleaved operation did not finish")
				}
			}
			current, err := f.workspace.GetTeamWorkflowRun(f.token, run.ID, f.generation)
			if err != nil || current.Status != "cancelled" || f.count(t, &model.TeamGenerationCharge{}) != 1 || f.count(t, &model.Task{}) != 1 {
				t.Fatalf("interleaved confirmation and cancellation: %+v %v", current, err)
			}
		})
	}
}

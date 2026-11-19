package team

import (
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type workflowCrashFixture struct {
	Database string `json:"database"`
	Team     string `json:"team"`
	Run      string `json:"run"`
	Canvas   string `json:"canvas"`
	Payload  string `json:"payload"`
	Balance  int64  `json:"balance"`
	Token    string `json:"token"`
}

func workflowCrashChild(t *testing.T, chain, afterCommit bool, statePath string) {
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
	if _, _, err := f.service.GrantPoints(f.team.ID, f.owner, "fund-crash-run", 20, ""); err != nil {
		t.Fatal(err)
	}
	account, err := f.service.PointAccount(f.team.ID, f.owner)
	if err != nil {
		t.Fatal(err)
	}
	var databases []struct{ Name, File string }
	if err := f.db.Raw("PRAGMA database_list").Scan(&databases).Error; err != nil || len(databases) == 0 {
		t.Fatalf("fixture database: %+v %v", databases, err)
	}
	var canvas model.CanvasProject
	if err := f.db.Where("id = ? AND user_id = ?", f.request.CanvasID, f.team.ID).First(&canvas).Error; err != nil {
		t.Fatal(err)
	}
	state, err := json.Marshal(workflowCrashFixture{Database: databases[0].File, Team: f.team.ID, Run: run.ID, Canvas: f.request.CanvasID, Payload: canvas.PayloadJSON, Balance: account.Account.Balance, Token: f.token})
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(statePath, state, 0600); err != nil {
		t.Fatal(err)
	}
	if afterCommit {
		var row model.TeamCanvasWorkflowRun
		if err := f.db.First(&row, "id = ?", run.ID).Error; err != nil {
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
		if err != nil {
			t.Fatalf("fixture failed before commit: %v", err)
		}
		os.Exit(74)
	}
	modelName := "TeamCanvasWorkflowRun"
	if chain {
		modelName = "TeamCanvasWorkflowRunStep"
	}
	if err := f.db.Callback().Update().After("gorm:update").Register("fixture:interrupt-before-commit", func(tx *gorm.DB) {
		updates, ok := tx.Statement.Dest.(map[string]any)
		if ok && tx.Statement.Schema != nil && tx.Statement.Schema.Name == modelName && updates["status"] == "submitting" && tx.Error == nil {
			os.Exit(73)
		}
	}); err != nil {
		t.Fatal(err)
	}
	_, err = f.workspace.ConfirmTeamWorkflowRun(f.token, run.ID, confirmation, f.generation)
	t.Fatalf("expected the fixture process to be interrupted before commit: %v", err)
}

func TestTeamWorkflowProcessInterruptionRecovery(t *testing.T) {
	if mode := os.Getenv("BEEFTV_ATOMIC_CRASH_CHILD"); mode != "" {
		workflowCrashChild(t, strings.HasPrefix(mode, "chain-"), strings.HasSuffix(mode, "-after"), os.Getenv("BEEFTV_ATOMIC_CRASH_STATE"))
		return
	}
	for _, mode := range []string{"single-before", "chain-before", "single-after", "chain-after"} {
		t.Run(mode, func(t *testing.T) {
			root := t.TempDir()
			statePath := filepath.Join(root, "fixture.json")
			executable, err := os.Executable()
			if err != nil {
				t.Fatal(err)
			}
			ctx, cancel := context.WithTimeout(context.Background(), 45*time.Second)
			defer cancel()
			cmd := exec.CommandContext(ctx, executable, "-test.run=^TestTeamWorkflowProcessInterruptionRecovery$", "-test.timeout=40s")
			cmd.Env = []string{
				"PATH=" + os.Getenv("PATH"), "SystemRoot=" + os.Getenv("SystemRoot"),
				"TEMP=" + root, "TMP=" + root, "TMPDIR=" + root,
				"BEEFTV_ATOMIC_CRASH_CHILD=" + mode, "BEEFTV_ATOMIC_CRASH_STATE=" + statePath,
			}
			output, err := cmd.CombinedOutput()
			wantExit := 73
			if strings.HasSuffix(mode, "-after") {
				wantExit = 74
			}
			if exit, ok := err.(*exec.ExitError); !ok || exit.ExitCode() != wantExit {
				t.Fatalf("fixture did not stop at the transaction boundary: %v\n%s", err, output)
			}
			raw, err := os.ReadFile(statePath)
			if err != nil {
				t.Fatal(err)
			}
			var state workflowCrashFixture
			if err := json.Unmarshal(raw, &state); err != nil {
				t.Fatal(err)
			}
			db, err := database.Open(database.Config{Driver: "sqlite", DSN: state.Database})
			if err != nil {
				t.Fatal(err)
			}
			connection, err := db.DB()
			if err != nil {
				t.Fatal(err)
			}
			defer connection.Close()
			if err := database.ConfigurePool(db); err != nil {
				t.Fatal(err)
			}
			if strings.HasSuffix(mode, "-after") {
				var stored model.TeamCanvasWorkflowRun
				if err := db.First(&stored, "id = ? AND team_id = ?", state.Run, state.Team).Error; err != nil || stored.Status != "submitting" {
					t.Fatalf("committed run after interruption: %+v %v", stored, err)
				}
				var charges, tasks, reservations int64
				if err := db.Model(&model.TeamGenerationCharge{}).Count(&charges).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Model(&model.Task{}).Count(&tasks).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", state.Team, "reserve").Count(&reservations).Error; err != nil {
					t.Fatal(err)
				}
				var account model.TeamPointAccount
				if err := db.First(&account, "team_id = ?", state.Team).Error; err != nil || charges != 1 || tasks != 1 || reservations != 1 || account.Balance != state.Balance-stored.ConfirmedPoints {
					t.Fatalf("committed admission after interruption: charges=%d tasks=%d reservations=%d balance=%d err=%v", charges, tasks, reservations, account.Balance, err)
				}
				service := app.NewLocal(repository.New(db), filepath.Join(root, "reopened-data"))
				defer service.Close()
				workspace := NewCanvasWorkspace(db, service.CanvasService(), service.ResourceService(), service)
				generation := NewGeneration(db, service, &workflowRunTasks{db: db})
				for i := 0; i < 2; i++ {
					view, err := workspace.GetTeamWorkflowRun(state.Token, state.Run, generation)
					if err != nil || view.Status != "running" || view.TaskID == "" || view.ChargeID == "" {
						t.Fatalf("original operation recovery: %+v %v", view, err)
					}
				}
				return
			}
			var run model.TeamCanvasWorkflowRun
			if err := db.First(&run, "id = ? AND team_id = ?", state.Run, state.Team).Error; err != nil || run.Status != "waiting_confirmation" {
				t.Fatalf("run after interruption: %+v %v", run, err)
			}
			if strings.HasPrefix(mode, "chain-") {
				var step model.TeamCanvasWorkflowRunStep
				if err := db.Where("run_id = ? AND sequence = 0", state.Run).First(&step).Error; err != nil || step.Status != "waiting_confirmation" {
					t.Fatalf("step after interruption: %+v %v", step, err)
				}
			}
			for _, target := range []any{&model.TeamGenerationCharge{}, &model.Task{}} {
				var count int64
				if err := db.Model(target).Count(&count).Error; err != nil || count != 0 {
					t.Fatalf("%T after interruption: %d %v", target, count, err)
				}
			}
			var reserveCount int64
			if err := db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", state.Team, "reserve").Count(&reserveCount).Error; err != nil || reserveCount != 0 {
				t.Fatalf("reservation after interruption: %d %v", reserveCount, err)
			}
			var account model.TeamPointAccount
			if err := db.First(&account, "team_id = ?", state.Team).Error; err != nil || account.Balance != state.Balance {
				t.Fatalf("balance after interruption: %d %v", account.Balance, err)
			}
			var canvas model.CanvasProject
			if err := db.Where("id = ? AND user_id = ?", state.Canvas, state.Team).First(&canvas).Error; err != nil || canvas.PayloadJSON != state.Payload {
				t.Fatalf("canvas changed after interruption: %v", err)
			}
		})
	}
}

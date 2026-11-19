package team

import (
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestUpscaleSettlementNeverRefundsUncertainDispatch(t *testing.T) {
	svc, db, group, owner := fixture(t)
	if _, _, err := svc.GrantPoints(group.ID, owner, "upscale-funds", 100, ""); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	future := now.Add(time.Minute)
	for _, item := range []struct {
		id, state, token string
		expiry           *time.Time
		status           model.TaskStatus
	}{
		{"unknown", model.TeamSendUncertain, "", nil, model.TaskStatusFailed},
		{"inflight", model.TeamSendUncertain, "active", &future, model.TaskStatusFailed},
		{"cancelled", model.TeamSendUncertain, "", nil, model.TaskStatusCancelled},
		{"unsent", model.TeamSendNotSent, "", nil, model.TaskStatusFailed},
	} {
		task := model.Task{ID: item.id, UserID: group.ID, Type: "canvas_image", Operation: "media.upscale.topaz", Status: item.status, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, StartedAt: &now}
		charge := model.TeamGenerationCharge{ID: "charge-" + item.id, TeamID: group.ID, MemberID: "member", TaskID: item.id, OperationID: "op-" + item.id, RequestHash: "hash", CanvasID: "canvas", NodeID: item.id, RouteRun: 1, Status: "reserved", Kind: "upscale", Points: 10, ModelKey: "beeftv::topaz-standard-v2"}
		attempt := model.RouteAttempt{ID: "attempt-" + item.id, TaskID: item.id, RouteRun: 1, AttemptNumber: 1, StartedAt: now}
		submission := model.ImageSubmission{AttemptID: attempt.ID, TaskID: item.id, UserID: group.ID, TeamSendState: item.state, TeamSendToken: item.token, TeamSendExpiresAt: item.expiry, CreatedAt: now}
		for _, row := range []any{&task, &charge, &attempt, &submission} {
			if err := db.Create(row).Error; err != nil {
				t.Fatal(err)
			}
		}
	}
	for repeat := 0; repeat < 2; repeat++ {
		account, err := svc.PointAccount(group.ID, owner)
		if err != nil || account.Account.Balance != 110 {
			t.Fatalf("reconciliation %d: %+v %v", repeat, account, err)
		}
		for id, status := range map[string]string{"unknown": "reserved", "inflight": "reserved", "cancelled": "reserved", "unsent": "refunded"} {
			var charge model.TeamGenerationCharge
			if err := db.Where("task_id = ?", id).First(&charge).Error; err != nil || charge.Status != status {
				t.Fatalf("%s: %+v %v", id, charge, err)
			}
		}
	}
}

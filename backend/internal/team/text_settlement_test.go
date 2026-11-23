package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func TestTeamTextManualRefundRequiresDefinitiveNoSend(t *testing.T) {
	for _, item := range []struct {
		name        string
		state       string
		response    bool
		wantStatus  string
		wantBalance int64
	}{
		{name: "sending", state: model.TeamTextSending, wantStatus: "reserved", wantBalance: 93},
		{name: "unknown", state: model.TeamTextUnknown, wantStatus: "reserved", wantBalance: 93},
		{name: "received", state: model.TeamTextReceived, wantStatus: "reserved", wantBalance: 93},
		{name: "conflicting receipt", state: model.TeamTextNotSent, response: true, wantStatus: "reserved", wantBalance: 93},
		{name: "ready", state: model.TeamTextReady, wantStatus: "refunded", wantBalance: 100},
		{name: "not sent", state: model.TeamTextNotSent, wantStatus: "refunded", wantBalance: 100},
	} {
		t.Run(item.name, func(t *testing.T) {
			service, db, group, owner := fixture(t)
			if err := db.AutoMigrate(&model.TeamTextSubmission{}); err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.TeamPointAccount{}).Where("team_id = ?", group.ID).Update("balance", 93).Error; err != nil {
				t.Fatal(err)
			}
			charge := model.TeamGenerationCharge{ID: "charge", TeamID: group.ID, MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "text", ModelKey: "fixture::model", Points: 7, RateRevision: 1, ConfigRevision: 1, CanvasRevision: 1}
			task := model.Task{ID: charge.TaskID, UserID: group.ID, ProjectID: charge.CanvasID, Type: "canvas_text", Status: model.TaskStatusCancelled, RouteRun: charge.RouteRun}
			submission := model.TeamTextSubmission{TaskID: charge.TaskID, TeamID: charge.TeamID, ChargeID: charge.ID, RouteRun: charge.RouteRun, ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), InputFingerprint: "input", RequestFingerprint: "request", TargetFingerprint: "target", HeaderFingerprint: "headers", MaxOutputTokens: 100, State: item.state}
			for _, value := range []any{&task, &charge, &submission} {
				if err := db.Create(value).Error; err != nil {
					t.Fatal(err)
				}
			}
			if item.response {
				if err := db.Create(&model.ApiCallLog{ID: "receipt", UserID: group.ID, TaskID: charge.TaskID, Method: "POST", StatusCode: 200}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if _, err := service.ResolveGeneration(group.ID, charge.ID, owner, "refunded", "合成核对"); !errors.Is(err, ErrGenerationReview) {
				t.Fatalf("manual refund result = %v", err)
			}
			var stored model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := db.First(&stored, "id = ?", charge.ID).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				t.Fatal(err)
			}
			if stored.Status != item.wantStatus || account.Balance != item.wantBalance {
				t.Fatalf("status=%s balance=%d; want %s/%d", stored.Status, account.Balance, item.wantStatus, item.wantBalance)
			}
			var manualEvents int64
			if err := db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND operation_id = ?", group.ID, "generation-manual:"+charge.ID).Count(&manualEvents).Error; err != nil || manualEvents != 0 {
				t.Fatalf("unexpected manual refund events = %d, err=%v", manualEvents, err)
			}
		})
	}
}

func TestTeamTextReconciliationRequiresDurableEvidence(t *testing.T) {
	for _, item := range []struct {
		name        string
		state       string
		status      model.TaskStatus
		result      string
		receipt     string
		attempt     bool
		response    bool
		missing     bool
		mismatch    bool
		wantStatus  string
		wantBalance int64
	}{
		{name: "cancelled before send", state: model.TeamTextReady, status: model.TaskStatusCancelled, wantStatus: "refunded", wantBalance: 100},
		{name: "transport proved not sent", state: model.TeamTextNotSent, status: model.TaskStatusFailed, wantStatus: "refunded", wantBalance: 100},
		{name: "send in flight", state: model.TeamTextSending, status: model.TaskStatusCancelled, wantStatus: "reserved", wantBalance: 93},
		{name: "send uncertain", state: model.TeamTextUnknown, status: model.TaskStatusFailed, wantStatus: "reserved", wantBalance: 93},
		{name: "response recovered after cancel", state: model.TeamTextReceived, status: model.TaskStatusCancelled, receipt: `{"mode":"text","text":"result"}`, wantStatus: "reserved", wantBalance: 93},
		{name: "durable success", state: model.TeamTextReceived, status: model.TaskStatusSucceeded, result: `{"mode":"text","text":"result"}`, receipt: `{"text":"result","mode":"text"}`, wantStatus: "settled", wantBalance: 93},
		{name: "mismatched success", state: model.TeamTextReceived, status: model.TaskStatusSucceeded, result: `{"mode":"text","text":"other"}`, receipt: `{"mode":"text","text":"result"}`, wantStatus: "reserved", wantBalance: 93},
		{name: "contradictory dispatch", state: model.TeamTextReady, status: model.TaskStatusCancelled, attempt: true, wantStatus: "reserved", wantBalance: 93},
		{name: "contradictory response", state: model.TeamTextNotSent, status: model.TaskStatusCancelled, response: true, wantStatus: "reserved", wantBalance: 93},
		{name: "missing submission", status: model.TaskStatusCancelled, missing: true, wantStatus: "reserved", wantBalance: 93},
		{name: "mismatched charge fingerprint", state: model.TeamTextReady, status: model.TaskStatusCancelled, mismatch: true, wantStatus: "reserved", wantBalance: 93},
	} {
		t.Run(item.name, func(t *testing.T) {
			_, db, group, _ := fixture(t)
			if err := db.AutoMigrate(&model.TeamTextSubmission{}); err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.TeamPointAccount{}).Where("team_id = ?", group.ID).Update("balance", 93).Error; err != nil {
				t.Fatal(err)
			}
			charge := model.TeamGenerationCharge{ID: "charge", TeamID: group.ID, MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "text", ModelKey: "fixture::model", Points: 7, RateRevision: 1, ConfigRevision: 1, CanvasRevision: 1}
			task := model.Task{ID: charge.TaskID, UserID: group.ID, ProjectID: charge.CanvasID, Type: "canvas_text", Status: item.status, RouteRun: charge.RouteRun, ResultJSON: item.result}
			submission := model.TeamTextSubmission{TaskID: charge.TaskID, TeamID: charge.TeamID, ChargeID: charge.ID, RouteRun: charge.RouteRun, ChargeFingerprint: model.TeamGenerationChargeFingerprint(charge), InputFingerprint: "input", RequestFingerprint: "request", TargetFingerprint: "target", HeaderFingerprint: "headers", MaxOutputTokens: 100, State: item.state, ResultJSON: item.receipt}
			for _, value := range []any{&task, &charge} {
				if err := db.Create(value).Error; err != nil {
					t.Fatal(err)
				}
			}
			if item.mismatch {
				submission.ChargeFingerprint = "mismatch"
			}
			if !item.missing {
				if err := db.Create(&submission).Error; err != nil {
					t.Fatal(err)
				}
			}
			if item.response {
				if err := db.Create(&model.ApiCallLog{ID: "receipt", UserID: group.ID, TaskID: charge.TaskID, Method: "POST", StatusCode: 200}).Error; err != nil {
					t.Fatal(err)
				}
			}
			if item.attempt {
				if err := db.Create(&model.RouteAttempt{ID: "attempt", TaskID: charge.TaskID, RouteRun: charge.RouteRun, AttemptNumber: 1, DispatchState: "submission_unknown"}).Error; err != nil {
					t.Fatal(err)
				}
			}
			for range 2 {
				if err := db.Transaction(func(tx *gorm.DB) error {
					if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", group.ID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
						return err
					}
					var current model.TeamGenerationCharge
					if err := tx.First(&current, "id = ?", charge.ID).Error; err != nil {
						return err
					}
					return reconcileCharge(tx, current)
				}); err != nil {
					t.Fatal(err)
				}
			}
			var current model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := db.First(&current, "id = ?", charge.ID).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&account, "team_id = ?", group.ID).Error; err != nil {
				t.Fatal(err)
			}
			if current.Status != item.wantStatus || account.Balance != item.wantBalance {
				t.Fatalf("status=%s balance=%d; want %s/%d", current.Status, account.Balance, item.wantStatus, item.wantBalance)
			}
		})
	}
}

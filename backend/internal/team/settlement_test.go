package team

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/taskruntime"
)

func TestTeamSettlementRequiresEvidenceAndIsIdempotent(t *testing.T) {
	s, db, group, owner := fixture(t)
	if _, _, err := s.GrantPoints(group.ID, owner, "initial", 100, ""); err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	refunded := "refunded"
	pending := "reserved"
	settled := "settled"
	for _, task := range []model.Task{
		{ID: "success", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusSucceeded, RouteRun: 1},
		{ID: "failed-unsent", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1},
		{ID: "unknown", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1, StartedAt: &now},
		{ID: "accepted", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, StartedAt: &now},
		{ID: "provider-refund", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, RouteRun: 1, BeefBillingState: &refunded},
		{ID: "provider-paid", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, RouteRun: 1, BeefBillingState: &settled},
		{ID: "provider-pending", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, RouteRun: 1, BeefBillingState: &pending},
		{ID: "cancelled-queued", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusCancelled, RouteRun: 1},
		{ID: "cancelled-started", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusCancelled, RouteRun: 1, StartedAt: &now},
		{ID: "new-route", UserID: group.ID, Type: "canvas_video", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 2},
	} {
		if err := db.Create(&task).Error; err != nil {
			t.Fatal(err)
		}
		charge := model.TeamGenerationCharge{ID: "charge-" + task.ID, TeamID: group.ID, MemberID: "member", OperationID: "op-" + task.ID, RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 10}
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Create(&model.RouteAttempt{ID: "accepted-attempt", TaskID: "accepted", RouteRun: 1, AttemptNumber: 1, DispatchState: "accepted", StartedAt: now}).Error; err != nil {
		t.Fatal(err)
	}
	want := map[string]string{"success": "settled", "failed-unsent": "refunded", "unknown": "reserved", "accepted": "reserved", "provider-refund": "refunded", "provider-paid": "settled", "provider-pending": "reserved", "cancelled-queued": "refunded", "cancelled-started": "reserved", "new-route": "reserved"}
	for attempt := 0; attempt < 2; attempt++ {
		account, err := s.PointAccount(group.ID, owner)
		if err != nil || account.Account.Balance != 130 {
			t.Fatalf("account after reconciliation %d: %+v %v", attempt, account, err)
		}
		for id, status := range want {
			var charge model.TeamGenerationCharge
			if err := db.First(&charge, "task_id = ?", id).Error; err != nil || charge.Status != status {
				t.Fatalf("%s: got %q want %q, err=%v", id, charge.Status, status, err)
			}
		}
	}
	var refunds int64
	if err := db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", group.ID, "refunded").Count(&refunds).Error; err != nil || refunds != 3 {
		t.Fatalf("refund count: %d %v", refunds, err)
	}
}

func TestOwnerReviewsUncertainGenerationOnce(t *testing.T) {
	s, db, group, owner := fixture(t)
	if _, _, err := s.GrantPoints(group.ID, owner, "initial", 100, ""); err != nil {
		t.Fatal(err)
	}
	pending := "reserved"
	for _, task := range []model.Task{
		{ID: "unknown-refund", UserID: group.ID, Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1},
		{ID: "unknown-settle", UserID: group.ID, Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1},
		{ID: "running", UserID: group.ID, Status: model.TaskStatusRunning, RouteRun: 1},
		{ID: "pending", UserID: group.ID, Status: model.TaskStatusFailed, RouteRun: 1, BeefBillingState: &pending},
		{ID: "different-route", UserID: group.ID, Status: model.TaskStatusFailed, RouteRun: 2},
		{ID: "success", UserID: group.ID, Status: model.TaskStatusSucceeded, RouteRun: 1},
	} {
		if err := db.Create(&task).Error; err != nil {
			t.Fatal(err)
		}
		charge := model.TeamGenerationCharge{ID: "charge-" + task.ID, TeamID: group.ID, MemberID: "member", OperationID: "op-" + task.ID, RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 10}
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	for _, actor := range []Principal{{MemberID: "member"}, {WorkspaceID: "other"}} {
		if _, err := s.ResolveGeneration(group.ID, "charge-unknown-refund", actor, "refunded", "上游账单确认未收费"); !errors.Is(err, ErrForbidden) {
			t.Fatalf("unauthorized review: %v", err)
		}
	}
	for _, id := range []string{"running", "pending", "different-route"} {
		if _, err := s.ResolveGeneration(group.ID, "charge-"+id, owner, "refunded", "上游账单确认未收费"); !errors.Is(err, ErrGenerationReview) {
			t.Fatalf("review of %s: %v", id, err)
		}
	}
	if _, err := s.ResolveGeneration(group.ID, "charge-unknown-refund", owner, "refunded", " "); !errors.Is(err, ErrInvalid) {
		t.Fatalf("empty evidence accepted: %v", err)
	}
	if _, err := s.ResolveGeneration(group.ID, "charge-success", owner, "refunded", "上游账单确认未收费"); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("successful task refunded manually: %v", err)
	}
	var success model.TeamGenerationCharge
	if err := db.First(&success, "id = ?", "charge-success").Error; err != nil || success.Status != "settled" {
		t.Fatalf("automatic settlement was not preserved: %+v %v", success, err)
	}
	for i := 0; i < 2; i++ {
		charge, err := s.ResolveGeneration(group.ID, "charge-unknown-refund", owner, "refunded", "上游账单确认未收费")
		if err != nil || charge.Status != "refunded" {
			t.Fatalf("refund replay %d: %+v %v", i, charge, err)
		}
	}
	for _, attempt := range []struct{ status, note string }{{"settled", "上游账单确认未收费"}, {"refunded", "其他依据"}} {
		if _, err := s.ResolveGeneration(group.ID, "charge-unknown-refund", owner, attempt.status, attempt.note); !errors.Is(err, ErrPointOperationConflict) {
			t.Fatalf("different replay accepted: %v", err)
		}
	}
	if _, err := s.ResolveGeneration(group.ID, "charge-unknown-settle", owner, "settled", "上游账单确认已收费"); err != nil {
		t.Fatal(err)
	}
	account, err := s.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 110 {
		t.Fatalf("review balance: %+v %v", account.Account, err)
	}
	var events []model.TeamPointEvent
	if err := db.Where("team_id = ? AND operation_id LIKE ?", group.ID, "generation-manual:%").Find(&events).Error; err != nil || len(events) != 2 {
		t.Fatalf("manual audit: %+v %v", events, err)
	}
	for _, event := range events {
		if event.ActorID != owner.WorkspaceID || event.Note == "" {
			t.Fatalf("manual audit omitted owner or evidence: %+v", event)
		}
	}
}

func TestConcurrentManualReviewsCannotDoubleApply(t *testing.T) {
	s, db, group, owner := fixture(t)
	if _, _, err := s.GrantPoints(group.ID, owner, "initial", 100, ""); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Task{ID: "unknown", UserID: group.ID, Status: model.TaskStatusFailed, Stage: "submission_unknown", RouteRun: 1}).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: group.ID, MemberID: "member", OperationID: "op", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: "unknown", RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 10}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	results := make(chan error, 2)
	for _, status := range []string{"settled", "refunded"} {
		wg.Add(1)
		go func(status string) {
			defer wg.Done()
			_, err := s.ResolveGeneration(group.ID, "charge", owner, status, "上游账单核对")
			results <- err
		}(status)
	}
	wg.Wait()
	close(results)
	success, conflicts := 0, 0
	for err := range results {
		switch {
		case err == nil:
			success++
		case errors.Is(err, ErrPointOperationConflict):
			conflicts++
		default:
			t.Fatal(err)
		}
	}
	var event model.TeamPointEvent
	if err := db.Where("team_id = ? AND operation_id = ?", group.ID, "generation-manual:charge").First(&event).Error; err != nil {
		t.Fatal(err)
	}
	account, err := s.PointAccount(group.ID, owner)
	wantBalance := int64(100)
	if event.Kind == "refunded" {
		wantBalance += 10
	}
	if err != nil || success != 1 || conflicts != 1 || account.Account.Balance != wantBalance {
		t.Fatalf("concurrent review: successes=%d conflicts=%d event=%+v account=%+v error=%v", success, conflicts, event, account.Account, err)
	}
}

func TestBatchReconciliationAndCostPagination(t *testing.T) {
	s, db, group, owner := fixture(t)
	var tasks []model.Task
	var charges []model.TeamGenerationCharge
	for i := 0; i < 105; i++ {
		id := fmt.Sprintf("%03d", i)
		status := model.TaskStatusSucceeded
		if i == 102 {
			status = model.TaskStatusFailed
		} else if i == 103 {
			status = model.TaskStatusQueued
		}
		if i < 104 {
			tasks = append(tasks, model.Task{ID: "task-" + id, UserID: group.ID, Status: status, Stage: "submission_unknown", RouteRun: 1})
		}
		charges = append(charges, model.TeamGenerationCharge{ID: "charge-" + id, TeamID: group.ID, MemberID: "member", OperationID: "op-" + id, RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: "task-" + id, RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 1})
	}
	if err := db.Create(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charges).Error; err != nil {
		t.Fatal(err)
	}
	first, err := s.GenerationCosts(group.ID, owner, 0)
	if err != nil || len(first) != 100 {
		t.Fatalf("first page: %d %v", len(first), err)
	}
	second, err := s.GenerationCosts(group.ID, owner, 100)
	if err != nil || len(second) != 5 {
		t.Fatalf("second page: %d %v", len(second), err)
	}
	seen := map[string]bool{}
	for _, item := range append(first, second...) {
		if seen[item.Charge.ID] {
			t.Fatalf("duplicate charge across pages: %s", item.Charge.ID)
		}
		seen[item.Charge.ID] = true
		if item.Charge.ID == "charge-102" && !item.Reviewable {
			t.Fatal("uncertain terminal task was not reviewable")
		}
		if (item.Charge.ID == "charge-103" || item.Charge.ID == "charge-104") && item.Reviewable {
			t.Fatalf("active or missing task was reviewable: %s", item.Charge.ID)
		}
	}
	if _, err := s.GenerationCosts(group.ID, owner, -1); !errors.Is(err, ErrInvalid) {
		t.Fatalf("negative page accepted: %v", err)
	}
	cursor, err := s.ReconcileBatch(context.Background(), "")
	if err != nil || cursor != "charge-099" {
		t.Fatalf("first batch: cursor=%q error=%v", cursor, err)
	}
	var settled int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("status = ?", "settled").Count(&settled).Error; err != nil || settled != 100 {
		t.Fatalf("first batch settled=%d error=%v", settled, err)
	}
	cursor, err = s.ReconcileBatch(context.Background(), cursor)
	if err != nil || cursor != "" {
		t.Fatalf("second batch: cursor=%q error=%v", cursor, err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("status = ?", "settled").Count(&settled).Error; err != nil || settled != 102 {
		t.Fatalf("second batch settled=%d error=%v", settled, err)
	}
	for _, id := range []string{"102", "103", "104"} {
		var charge model.TeamGenerationCharge
		if err := db.First(&charge, "id = ?", "charge-"+id).Error; err != nil || charge.Status != "reserved" {
			t.Fatalf("uncertain, active or missing task changed: %+v %v", charge, err)
		}
	}
	cancelled, cancel := context.WithCancel(context.Background())
	cancel()
	if _, err := s.ReconcileBatch(cancelled, ""); !errors.Is(err, context.Canceled) {
		t.Fatalf("cancelled scan: %v", err)
	}
}

func TestPointFundingLeavesRoomForPendingRefunds(t *testing.T) {
	s, db, group, owner := fixture(t)
	if err := db.Create(&model.Task{ID: "pending-task", UserID: group.ID, Status: model.TaskStatusRunning}).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.TeamGenerationCharge{ID: "pending-charge", TeamID: group.ID, MemberID: "member", OperationID: "pending", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: "pending-task", Status: "reserved", ModelKey: "c::m", Resolution: "720p", Points: 20}).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPoints(group.ID, owner, "overflow", maxPoints-19, ""); !errors.Is(err, ErrPointLimit) {
		t.Fatalf("funding left no room for refund: %v", err)
	}
	if _, account, err := s.GrantPoints(group.ID, owner, "fits", maxPoints-20, ""); err != nil || account.Balance != maxPoints-20 {
		t.Fatalf("valid funding: %+v %v", account, err)
	}
}

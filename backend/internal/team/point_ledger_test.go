package team

import (
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/model"
)

func ledgerFixture(t *testing.T) (*Service, *gorm.DB, model.Team, model.TeamMember, Principal) {
	t.Helper()
	s, db, _, owner := fixture(t)
	root, _, err := s.Register("point-owner", "积分管理员", "fixture-owner-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	group, member, _, err := s.CreateTeamForAccount(root.ID, owner.WorkspaceID, "剪辑组")
	if err != nil {
		t.Fatal(err)
	}
	return s, db, group, member, AccountPointPrincipal(owner.WorkspaceID, root.ID)
}

func TestPointCorrectionRetainsOriginalAndRejectsDoubleSpending(t *testing.T) {
	s, db, group, member, root := ledgerFixture(t)
	zero, oneHundred, eighty, seventy := int64(0), int64(100), int64(80), int64(70)
	grant, _, err := s.GrantPointsAtBalance(group.ID, root, "credit", 100, "拍摄预算", &zero)
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.GrantPointsAtBalance(group.ID, root, "stale-preview", 1, "", &zero); !errors.Is(err, ErrPointBalanceChanged) {
		t.Fatalf("stale preview %v", err)
	}
	if replay, _, err := s.GrantPointsAtBalance(group.ID, root, "credit", 100, "拍摄预算", &zero); err != nil || replay.ID != grant.ID {
		t.Fatalf("grant replay %v", err)
	}
	req := PointCorrection{OperationID: "adjust", ExpectedTotal: &oneHundred, CorrectedTotal: &eighty, Reason: "更正录入"}
	adjust := func(p Principal, r PointCorrection) (model.TeamPointEvent, error) {
		return s.CorrectPointGrant(group.ID, grant.ID, p, r)
	}
	if _, err := adjust(Principal{MemberID: member.ID}, req); !errors.Is(err, ErrForbidden) {
		t.Fatalf("member correction %v", err)
	}
	first, err := adjust(root, req)
	if err != nil || first.Amount != -20 || first.ActorID != root.pointAccountID || first.SourceEventID != grant.ID {
		t.Fatalf("first adjustment %+v %v", first, err)
	}
	left := make(chan error, 2)
	var ready sync.WaitGroup
	ready.Add(2)
	for i := range 2 {
		go func(i int) {
			ready.Done()
			ready.Wait()
			_, err := adjust(root, PointCorrection{OperationID: fmt.Sprintf("parallel-%d", i), ExpectedTotal: &eighty, CorrectedTotal: &seventy, Reason: "并发核对"})
			left <- err
		}(i)
	}
	var succeeded, stale int
	for range 2 {
		switch err := <-left; {
		case err == nil:
			succeeded++
		case errors.Is(err, ErrPointGrantChanged):
			stale++
		default:
			t.Fatalf("simultaneous correction: %v", err)
		}
	}
	if succeeded != 1 || stale != 1 {
		t.Fatalf("accepted %d, stale %d", succeeded, stale)
	}
	replay, err := adjust(root, req)
	if err != nil || replay.ID != first.ID {
		t.Fatalf("lost response after later correction %v", err)
	}
	changed := req
	changed.Reason = "不同请求"
	if _, err := adjust(root, changed); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("reused number %v", err)
	}
	view, err := s.PointLedger(group.ID, root, LedgerFilter{Page: 1, Size: 10})
	if err != nil || view.Total != 3 {
		t.Fatalf("audit rows %+v %v", view, err)
	}
	if original := view.Items[2]; original.ID != grant.ID || original.Amount != 100 || original.EffectiveTotal == nil || *original.EffectiveTotal != 70 || original.ActorName != "积分管理员" {
		t.Fatalf("original %+v", original)
	}
	if err := db.Model(&model.TeamPointAccount{}).Where("team_id=?", group.ID).Update("balance", 3).Error; err != nil {
		t.Fatal(err)
	}
	void := PointCorrection{OperationID: "void", ExpectedTotal: &seventy, CorrectedTotal: &zero, Reason: "取消错发"}
	if _, err := adjust(root, void); !errors.Is(err, ErrPointCorrectionFunds) {
		t.Fatalf("overspend %v", err)
	}
	if _, _, err := s.GrantPoints(group.ID, root, "replenish", 67, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := adjust(root, void); err != nil {
		t.Fatal(err)
	}
	if _, err := adjust(root, PointCorrection{OperationID: "restore", ExpectedTotal: &zero, CorrectedTotal: &eighty, Reason: "补发"}); err != nil {
		t.Fatal(err)
	}
	balance, err := s.AvailablePoints(group.ID, member.ID, 0)
	if err != nil || balance.TeamBalance != 80 {
		t.Fatalf("final balance %+v %v", balance, err)
	}
}

func TestPointLedgerStablePagingAndMemberAvailability(t *testing.T) {
	s, db, group, member, root := ledgerFixture(t)
	if _, _, err := s.GrantPoints(group.ID, root, "budget", 32, ""); err != nil {
		t.Fatal(err)
	}
	limit := int64(45)
	if err := s.SetMemberPointLimit(group.ID, member.ID, root, &limit, 0); err != nil {
		t.Fatal(err)
	}
	canvas := model.CanvasProject{ID: "real-canvas", UserID: group.ID, Title: "第七场"}
	if err := db.Create(&canvas).Error; err != nil {
		t.Fatal(err)
	}
	for i, status := range []string{"settled", "reserved", "refunded"} {
		task := model.Task{ID: fmt.Sprintf("task-%d", i), UserID: group.ID, RouteRun: 1, Status: model.TaskStatusRunning}
		charge := model.TeamGenerationCharge{ID: fmt.Sprintf("charge-%d", i), TeamID: group.ID, MemberID: member.ID, OperationID: task.ID, CanvasID: canvas.ID, NodeID: "clip", TaskID: task.ID, RouteRun: 1, Status: status, Kind: "video", ModelKey: "demo::clip", Points: 10}
		if err := db.Create(&task).Error; err != nil {
			t.Fatal(err)
		}
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	requireAvailability := func(need, available int64, shortage string) {
		t.Helper()
		v, err := s.AvailablePoints(group.ID, member.ID, need)
		if err != nil || v.Available != available || v.Shortage != shortage {
			t.Fatalf("required %d: %+v %v", need, v, err)
		}
	}
	requireAvailability(25, 25, "")
	requireAvailability(26, 25, "member")
	requireAvailability(40, 25, "both")
	if err := checkMemberPointLimit(db, group.ID, member.ID, 26); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("admission differs: %v", err)
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, root, nil, 1); err != nil {
		t.Fatal(err)
	}
	requireAvailability(40, 32, "team")
	if _, err := s.AvailablePoints(group.ID, "different", 1); err == nil {
		t.Fatal("read unrelated member")
	}
	if _, err := s.PointLedger(group.ID, Principal{MemberID: member.ID}, LedgerFilter{Page: 1, Size: 20}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("member ledger: %v", err)
	}
	stamp := time.Date(2026, 1, 20, 12, 0, 0, 0, time.UTC)
	var events []model.TeamPointEvent
	for i := range 121 {
		id := fmt.Sprintf("entry-%03d", i)
		events = append(events, model.TeamPointEvent{ID: id, TeamID: group.ID, OperationID: id, ActorID: member.ID, Kind: "reserve", Amount: -10, MemberID: member.ID, ChargeID: "charge-1", CreatedAt: stamp.Add(time.Duration(i) * time.Second)})
	}
	if err := db.CreateInBatches(events, 40).Error; err != nil {
		t.Fatal(err)
	}
	f := LedgerFilter{Page: 1, Size: 100, Kind: "reserve", MemberID: member.ID, From: stamp, Until: stamp.Add(121 * time.Second)}
	page, err := s.PointLedger(group.ID, root, f)
	if err != nil || page.Total != 121 || len(page.Items) != 100 || page.Items[0].ID != "entry-120" {
		t.Fatalf("page 1: %d %v", page.Total, err)
	}
	e := page.Items[0]
	if e.ActorName != member.DisplayName || e.MemberName != member.DisplayName || e.CanvasID != canvas.ID || e.CanvasTitle != canvas.Title || !e.CanvasAvailable || e.TaskID != "task-1" || e.TaskStatus != string(model.TaskStatusRunning) || e.NodeID != "clip" || e.ModelKey != "demo::clip" || e.ChargePoints != 10 {
		t.Fatalf("task relationship %+v", e)
	}
	late := events[0]
	late.ID = "late"
	late.OperationID = "late"
	late.CreatedAt = stamp.Add(118 * time.Second)
	if err := db.Create(&late).Error; err != nil {
		t.Fatal(err)
	}
	f.Page = 2
	f.Snapshot = page.Snapshot
	last, err := s.PointLedger(group.ID, root, f)
	if err != nil || last.Total != 121 || len(last.Items) != 21 || last.Items[0].ID != "entry-020" || last.Items[20].ID != "entry-000" {
		t.Fatalf("page 2: %+v %v", last, err)
	}
	f.Page = 1
	f.Snapshot = 0
	f.Until = stamp.Add(time.Second)
	only, err := s.PointLedger(group.ID, root, f)
	if err != nil || only.Total != 1 || only.Items[0].ID != "entry-000" {
		t.Fatalf("inclusive/exclusive date: %+v %v", only, err)
	}
}

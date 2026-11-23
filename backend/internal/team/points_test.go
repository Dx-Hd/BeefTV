package team

import (
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestMemberPointUsageScopeAndSettlementStates(t *testing.T) {
	s, db, group, owner := fixture(t)
	join := func(name, role string) model.TeamMember {
		t.Helper()
		_, invite, err := s.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, _, err := s.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member
	}
	admin := join("admin", RoleAdmin)
	editor := join("editor", RoleEditor)
	viewer := join("viewer", RoleViewer)
	for _, charge := range []model.TeamGenerationCharge{
		{ID: "one", TeamID: group.ID, MemberID: editor.ID, OperationID: "one", TaskID: "one", Status: "settled", Points: 195, APICostMicros: 987654},
		{ID: "two", TeamID: group.ID, MemberID: editor.ID, OperationID: "two", TaskID: "two", Status: "reserved", Points: 405},
		{ID: "three", TeamID: group.ID, MemberID: editor.ID, OperationID: "three", TaskID: "three", Status: "refunded", Points: 405},
		{ID: "four", TeamID: group.ID, MemberID: viewer.ID, OperationID: "four", TaskID: "four", Status: "settled", Points: maxPoints},
		{ID: "five", TeamID: group.ID, MemberID: viewer.ID, OperationID: "five", TaskID: "five", Status: "settled", Points: 1},
		{ID: "foreign", TeamID: "other-team", MemberID: editor.ID, OperationID: "foreign", TaskID: "foreign", Status: "settled", Points: 77},
	} {
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	for _, actor := range []Principal{owner, {MemberID: admin.ID}} {
		items, err := s.MemberPointUsage(group.ID, actor)
		if err != nil || len(items) != 3 {
			t.Fatalf("manager usage: %+v %v", items, err)
		}
		byMember := map[string]MemberPointUsage{}
		for _, item := range items {
			byMember[item.MemberID] = item
		}
		if got := byMember[editor.ID]; got.Settled != 195 || got.Reserved != 405 || got.Refunded != 405 || got.SettledCapped {
			t.Fatalf("editor usage: %+v", got)
		}
		if got := byMember[viewer.ID]; got.Settled != maxPoints || !got.SettledCapped {
			t.Fatalf("usage overflow: %+v", got)
		}
		raw, _ := json.Marshal(items)
		if strings.Contains(string(raw), "987654") || strings.Contains(string(raw), "apiCost") {
			t.Fatalf("usage exposed cost: %s", raw)
		}
	}
	own, err := s.MemberPointUsage(group.ID, Principal{MemberID: editor.ID})
	if err != nil || len(own) != 1 || own[0].MemberID != editor.ID {
		t.Fatalf("editor saw other usage: %+v %v", own, err)
	}
	own, err = s.MemberPointUsage(group.ID, Principal{MemberID: viewer.ID})
	if err != nil || len(own) != 1 || own[0].MemberID != viewer.ID {
		t.Fatalf("viewer saw other usage: %+v %v", own, err)
	}
	if _, err := s.MemberPointUsage("other-team", Principal{MemberID: admin.ID}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("cross-team usage: %v", err)
	}
	if err := s.UpdateMember(group.ID, editor.ID, owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := s.MemberPointUsage(group.ID, Principal{MemberID: editor.ID}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("disabled member saw usage: %v", err)
	}
}

func TestGenerationCostsDistinguishUnknownFromConfiguredZero(t *testing.T) {
	s, db, group, owner := fixture(t)
	for _, charge := range []model.TeamGenerationCharge{
		{ID: "transcription", TeamID: group.ID, MemberID: "member", OperationID: "transcription", TaskID: "transcription", Status: "settled", Kind: "transcription", Points: 10},
		{ID: "text", TeamID: group.ID, MemberID: "member", OperationID: "text", TaskID: "text", Status: "settled", Kind: "text", Points: 5},
		{ID: "free-image", TeamID: group.ID, MemberID: "member", OperationID: "free-image", TaskID: "free-image", Status: "settled", Kind: "image", Points: 1},
		{ID: "paid-image", TeamID: group.ID, MemberID: "member", OperationID: "paid-image", TaskID: "paid-image", Status: "settled", Kind: "image", Points: 2, APICostMicros: 400000},
		{ID: "art-critique", TeamID: group.ID, MemberID: "member", OperationID: "art-critique", TaskID: "art-critique", Status: "reserved", Kind: "art-critique", Points: 3, APICostMicros: 123456, RouteRun: 1},
	} {
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Create(&model.Task{ID: "art-critique", UserID: group.ID, Type: "team_art_critique", Status: model.TaskStatusFailed, RouteRun: 1}).Error; err != nil {
		t.Fatal(err)
	}
	items, err := s.GenerationCosts(group.ID, owner, 0)
	if err != nil || len(items) != 5 {
		t.Fatalf("costs: %+v %v", items, err)
	}
	byID := map[string]GenerationCostView{}
	for _, item := range items {
		byID[item.Charge.ID] = item
	}
	for _, id := range []string{"transcription", "text"} {
		item := byID[id]
		if item.APICostMicros != nil || item.APICostMicrosPerSec != nil || item.APICostMicrosPerThousand != nil {
			t.Fatalf("%s cost incorrectly treated as known: %+v", id, item)
		}
		raw, err := json.Marshal(item)
		if err != nil || !strings.Contains(string(raw), `"apiCostMicros":null`) {
			t.Fatalf("%s cost JSON: %s %v", id, raw, err)
		}
	}
	for id, want := range map[string]int64{"free-image": 0, "paid-image": 400000} {
		cost := byID[id].APICostMicros
		if cost == nil || *cost != want {
			t.Fatalf("%s configured cost: %v", id, cost)
		}
	}
	art := byID["art-critique"]
	if art.APICostMicros == nil || *art.APICostMicros != 123456 || art.APICostMicrosPerSec != nil || art.APICostMicrosPerThousand != nil || art.Reviewable {
		t.Fatalf("art critique cost or review state incorrect: %+v", art)
	}
	if _, err := s.GenerationCosts(group.ID, Principal{MemberID: "member"}, 0); !errors.Is(err, ErrForbidden) {
		t.Fatalf("member could read owner cost: %v", err)
	}
}

func TestMemberPointLimitIsOwnerControlledAndRefundAware(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, _, err := s.Join(invite, "limited", "成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	_, adminInvite, err := s.Invite(group.ID, owner, RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	admin, _, err := s.Join(adminInvite, "admin", "管理员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	limit := int64(500)
	if err := s.SetMemberPointLimit(group.ID, member.ID, Principal{MemberID: admin.ID}, &limit, 0); !errors.Is(err, ErrForbidden) {
		t.Fatalf("team admin changed owner limit: %v", err)
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 0); err != nil {
		t.Fatal(err)
	}
	for _, charge := range []model.TeamGenerationCharge{
		{ID: "settled", TeamID: group.ID, MemberID: member.ID, OperationID: "settled", TaskID: "settled", Status: "settled", Points: 195},
		{ID: "reserved", TeamID: group.ID, MemberID: member.ID, OperationID: "reserved", TaskID: "reserved", Status: "reserved", Points: 100},
		{ID: "refunded", TeamID: group.ID, MemberID: member.ID, OperationID: "refunded", TaskID: "refunded", Status: "refunded", Points: 405},
	} {
		if err := db.Create(&charge).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := checkMemberPointLimit(db, group.ID, member.ID, 205); err != nil {
		t.Fatalf("remaining limit was rejected: %v", err)
	}
	if err := checkMemberPointLimit(db, group.ID, member.ID, 206); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("limit overrun accepted: %v", err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "reserved").Update("status", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	if err := checkMemberPointLimit(db, group.ID, member.ID, 305); err != nil {
		t.Fatalf("refund did not release limit: %v", err)
	}
	usage, err := s.MemberPointUsage(group.ID, Principal{MemberID: member.ID})
	if err != nil || len(usage) != 1 || usage[0].Limit == nil || *usage[0].Limit != 500 || usage[0].LimitRevision != 1 {
		t.Fatalf("member limit not visible: %+v %v", usage, err)
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, nil, 0); err == nil {
		t.Fatal("stale limit change accepted")
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, nil, 1); err != nil {
		t.Fatal(err)
	}
	if err := checkMemberPointLimit(db, group.ID, member.ID, maxPoints); err != nil {
		t.Fatalf("removed limit still applied: %v", err)
	}
	limit = 100
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 1); err == nil {
		t.Fatal("stale limit change succeeded after removal")
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, owner, &limit, 2); err != nil {
		t.Fatal(err)
	}
	if err := checkMemberPointLimit(db, group.ID, member.ID, 1); !errors.Is(err, ErrGenerationQuota) {
		t.Fatalf("lowered limit ignored prior spending: %v", err)
	}
	var events int64
	if err := db.Model(&model.TeamPointEvent{}).Where("team_id = ? AND kind = ?", group.ID, "limit").Count(&events).Error; err != nil || events != 3 {
		t.Fatalf("limit audit events: %d %v", events, err)
	}
}

func TestTeamPointGrantIsAtomicAndIdempotent(t *testing.T) {
	s, _, team, owner := fixture(t)
	_, invite, err := s.Invite(team.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, _, err := s.Join(invite, "viewer", "成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	viewer := Principal{MemberID: member.ID}
	if _, _, err := s.GrantPoints(team.ID, viewer, "forbidden", 50, ""); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer granted points: %v", err)
	}
	var wg sync.WaitGroup
	errs := make(chan error, 2)
	for i := 0; i < 2; i++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, _, err := s.GrantPoints(team.ID, owner, "grant-1", 500, "后台备注")
			errs <- err
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}
	account, err := s.PointAccount(team.ID, owner)
	if err != nil || account.Account.Balance != 500 || len(account.Events) != 1 || account.Events[0].Note != "后台备注" {
		t.Fatalf("owner account: %+v %v", account, err)
	}
	visible, err := s.PointAccount(team.ID, viewer)
	if err != nil || visible.Account.Balance != 500 || visible.Events[0].Note != "" || visible.Events[0].ActorID != "" || visible.Events[0].OperationID != "" {
		t.Fatalf("viewer account: %+v %v", visible, err)
	}
	_, adminInvite, err := s.Invite(team.ID, owner, RoleAdmin, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	admin, _, err := s.Join(adminInvite, "admin", "团队管理员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	memberAdminView, err := s.PointAccount(team.ID, Principal{MemberID: admin.ID})
	if err != nil || len(memberAdminView.Events) != 1 || memberAdminView.Events[0].Note != "" || memberAdminView.Events[0].ActorID != "" || memberAdminView.Events[0].OperationID != "" {
		t.Fatalf("member admin account exposed owner notes: %+v %v", memberAdminView, err)
	}
	if _, _, err := s.GrantPoints(team.ID, Principal{MemberID: admin.ID}, "member-admin-grant", 100, ""); !errors.Is(err, ErrForbidden) {
		t.Fatalf("member admin minted team points: %v", err)
	}
	if _, _, err := s.GrantPoints(team.ID, owner, "grant-1", 501, "后台备注"); !errors.Is(err, ErrPointOperationConflict) {
		t.Fatalf("different replay: %v", err)
	}
	if _, _, err := s.GrantPoints(team.ID, owner, "negative", -1, ""); !errors.Is(err, ErrInvalid) {
		t.Fatalf("negative grant: %v", err)
	}
	if _, _, err := s.GrantPoints(team.ID, owner, "overflow", maxPoints, ""); !errors.Is(err, ErrPointLimit) {
		t.Fatalf("overflow: %v", err)
	}
	after, err := s.PointAccount(team.ID, owner)
	if err != nil || after.Account.Balance != 500 || len(after.Events) != 1 {
		t.Fatalf("rejected grants changed account: %+v %v", after, err)
	}
}

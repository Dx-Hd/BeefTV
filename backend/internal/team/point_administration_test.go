package team

import (
	"errors"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestAccountPointAdministrationRequiresCurrentSuperAdmin(t *testing.T) {
	s, db, _, owner := fixture(t)
	root, _, err := s.Register("root", "站点管理员", "test-account-password")
	if err != nil {
		t.Fatal(err)
	}
	manager, err := s.AdminCreateAccountUser(root.ID, "manager", "团队管理员", "test-account-password")
	if err != nil {
		t.Fatal(err)
	}
	group, member, _, err := s.CreateTeamForAccount(manager.ID, owner.WorkspaceID, "制作组")
	if err != nil {
		t.Fatal(err)
	}
	if _, err = s.UpdateSystemPermissionUser(root.ID, manager.ID, []string{"points"}); err != nil {
		t.Fatal(err)
	}
	rootActor := AccountPointPrincipal(owner.WorkspaceID, root.ID)
	managerActor := AccountPointPrincipal(owner.WorkspaceID, manager.ID)
	cap := int64(40)
	denied := func(actor Principal) {
		t.Helper()
		if _, err := s.PointAdminTeams(actor); !errors.Is(err, ErrForbidden) {
			t.Fatalf("list: %v", err)
		}
		if _, err := s.PointAdministration(group.ID, actor); !errors.Is(err, ErrForbidden) {
			t.Fatalf("detail: %v", err)
		}
		if _, _, err := s.GrantPoints(group.ID, actor, "forbidden", 1, ""); !errors.Is(err, ErrForbidden) {
			t.Fatalf("grant: %v", err)
		}
		if err := s.SetMemberPointLimit(group.ID, member.ID, actor, &cap, 0); !errors.Is(err, ErrForbidden) {
			t.Fatalf("limit: %v", err)
		}
	}
	denied(managerActor)
	denied(AccountPointPrincipal(owner.WorkspaceID, ""))
	denied(Principal{MemberID: member.ID})

	if err := db.Create(&model.Workspace{ID: "foreign", Name: "外部工作区"}).Error; err != nil {
		t.Fatal(err)
	}
	foreign, err := s.Create("foreign", "外部团队")
	if err != nil {
		t.Fatal(err)
	}
	teams, err := s.PointAdminTeams(rootActor)
	if err != nil {
		t.Fatal(err)
	}
	for _, item := range teams {
		if item.ID == foreign.ID {
			t.Fatal("foreign team listed")
		}
	}
	if _, _, err := s.GrantPoints(foreign.ID, rootActor, "cross", 8, ""); !errors.Is(err, ErrForbidden) {
		t.Fatalf("foreign grant: %v", err)
	}
	if err := s.SetMemberPointLimit(foreign.ID, member.ID, rootActor, &cap, 0); !errors.Is(err, ErrForbidden) {
		t.Fatalf("foreign limit: %v", err)
	}
	for range 2 {
		if _, _, err := s.GrantPoints(group.ID, rootActor, "same-credit", 100, ""); err != nil {
			t.Fatal(err)
		}
	}
	if err := s.SetMemberPointLimit(group.ID, member.ID, rootActor, &cap, 0); err != nil {
		t.Fatal(err)
	}
	view, err := s.PointAdministration(group.ID, rootActor)
	if err != nil || view.Account.Balance != 100 || len(view.Events) != 2 || len(view.Usage) != 1 || view.Usage[0].Limit == nil || *view.Usage[0].Limit != 40 {
		t.Fatalf("point administration did not return the committed grant and cap: %+v %v", view, err)
	}
	for _, event := range view.Events {
		if event.ActorID != root.ID {
			t.Fatal("missing authenticated audit actor")
		}
	}
	if _, err := s.AdminManageAccountUser(root.ID, manager.ID, nil, "", true); err != nil {
		t.Fatal(err)
	}
	denied(rootActor)
	if err := s.SetMemberPointLimit(group.ID, member.ID, managerActor, nil, 1); err != nil {
		t.Fatal(err)
	}
	view, err = s.PointAdministration(group.ID, managerActor)
	if err != nil || view.Account.Balance != 100 || view.Usage[0].Limit != nil {
		t.Fatalf("transfer: %v", err)
	}
}

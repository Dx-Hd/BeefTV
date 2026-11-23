package team

import (
	"encoding/json"
	"errors"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func teamBool(value bool) *bool { return &value }

func fixture(t *testing.T) (*Service, *gorm.DB, model.Team, Principal) {
	t.Helper()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: filepath.Join(t.TempDir(), "team.db")})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	if err := database.MigrateLocalSchema(db); err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	service := New(db)
	team, err := service.Create("owner", "测试团队")
	if err != nil {
		t.Fatal(err)
	}
	return service, db, team, Principal{WorkspaceID: "owner"}
}

func TestInvitationMembershipAndRevocation(t *testing.T) {
	s, _, team, owner := fixture(t)
	invite, value, err := s.Invite(team.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(value, "Member", "成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if member.TeamID != team.ID || member.Role != RoleEditor || member.Login != "member" {
		t.Fatalf("member: %+v", member)
	}
	if _, _, err := s.Join(value, "second", "成员二", "a-secure-passphrase"); !errors.Is(err, ErrInvitation) {
		t.Fatalf("reused invitation: %v", err)
	}
	actor, err := s.Authenticate(token)
	if err != nil || actor.ID != member.ID {
		t.Fatalf("authentication: %+v %v", actor, err)
	}
	if _, _, err := s.Invite(team.ID, Principal{MemberID: member.ID}, RoleAdmin, time.Now().Add(time.Hour)); !errors.Is(err, ErrForbidden) {
		t.Fatalf("editor invited admin: %v", err)
	}
	if _, err := s.Members(team.ID, Principal{WorkspaceID: "other"}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("cross-workspace access: %v", err)
	}
	for _, item := range []any{invite, member} {
		raw, _ := json.Marshal(item)
		if strings.Contains(string(raw), value) || strings.Contains(string(raw), token) || strings.Contains(string(raw), "PasswordHash") || strings.Contains(string(raw), "SecretHash") || strings.Contains(string(raw), "a-secure-passphrase") {
			t.Fatalf("private identity fields leaked: %s", raw)
		}
	}
	if err := s.UpdateMember(team.ID, member.ID, owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Authenticate(token); !errors.Is(err, ErrCredentials) {
		t.Fatalf("deactivated member remains authenticated: %v", err)
	}
	if _, _, err := s.Login(team.ID, "member", "a-secure-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("deactivated member logged in: %v", err)
	}
}

func TestInvitationIsConsumedOnlyOnceConcurrently(t *testing.T) {
	s, _, team, owner := fixture(t)
	_, invite, err := s.Invite(team.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	var wg sync.WaitGroup
	results := make(chan error, 2)
	for _, login := range []string{"first", "second"} {
		wg.Add(1)
		go func(login string) {
			defer wg.Done()
			_, _, err := s.Join(invite, login, login, "a-secure-passphrase")
			results <- err
		}(login)
	}
	wg.Wait()
	close(results)
	var succeeded, rejected int
	for err := range results {
		if err == nil {
			succeeded++
		} else if errors.Is(err, ErrInvitation) {
			rejected++
		} else {
			t.Fatal(err)
		}
	}
	if succeeded != 1 || rejected != 1 {
		t.Fatalf("succeeded=%d rejected=%d", succeeded, rejected)
	}
}

func TestTeamGroupsAreScopedAndPermissionsRechecked(t *testing.T) {
	s, _, team, owner := fixture(t)
	_, invite, err := s.Invite(team.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(invite, "viewer", "成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	group, err := s.CreateGroup(team.ID, owner, "分镜组")
	if err != nil {
		t.Fatal(err)
	}
	if err := s.SetGroupMember(team.ID, group.ID, member.ID, owner, true); err != nil {
		t.Fatal(err)
	}
	groups, links, err := s.Groups(team.ID, Principal{MemberID: member.ID})
	if err != nil || len(groups) != 1 || len(links) != 1 {
		t.Fatalf("groups=%+v links=%+v err=%v", groups, links, err)
	}
	if _, err := s.CreateGroup(team.ID, Principal{MemberID: member.ID}, "非法"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer created group: %v", err)
	}
	if err := s.RenameGroup(team.ID, group.ID, Principal{MemberID: member.ID}, "非法"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer renamed group: %v", err)
	}
	if err := s.DeleteGroup(team.ID, group.ID, Principal{MemberID: member.ID}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer deleted group: %v", err)
	}
	other, err := s.Create("owner", "另一团队")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := s.CreateGroup(other.ID, owner, "其他分组")
	if err != nil {
		t.Fatal(err)
	}
	if err := s.RenameGroup(team.ID, foreign.ID, owner, "非法"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("renamed another team's group: %v", err)
	}
	if err := s.DeleteGroup(team.ID, foreign.ID, owner); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("deleted another team's group: %v", err)
	}
	if err := s.RenameGroup(team.ID, group.ID, owner, "新分镜组"); err != nil {
		t.Fatal(err)
	}
	groups, links, err = s.Groups(team.ID, owner)
	if err != nil || len(groups) != 1 || groups[0].Name != "新分镜组" || len(links) != 1 {
		t.Fatalf("rename lost group links: %+v %+v %v", groups, links, err)
	}
	if err := s.UpdateMember(team.ID, member.ID, owner, RoleAdmin, teamBool(true)); err != nil {
		t.Fatal(err)
	}
	authenticated, err := s.Authenticate(token)
	if err != nil || authenticated.Role != RoleAdmin {
		t.Fatalf("role was not reloaded: %+v %v", authenticated, err)
	}
	if _, err := s.CreateGroup(team.ID, Principal{MemberID: authenticated.ID}, "制作组"); err != nil {
		t.Fatal(err)
	}
	if err := s.DeleteGroup(team.ID, group.ID, Principal{MemberID: authenticated.ID}); err != nil {
		t.Fatal(err)
	}
	groups, links, err = s.Groups(team.ID, owner)
	if err != nil || len(groups) != 1 || groups[0].Name != "制作组" || len(links) != 0 {
		t.Fatalf("delete left group links: %+v %+v %v", groups, links, err)
	}
	if _, err := s.Authenticate(token); err != nil {
		t.Fatalf("deleting group affected member: %v", err)
	}
}

func TestMemberPartialUpdatesPreserveUnchangedFields(t *testing.T) {
	s, _, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.Join(invite, "editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if err := s.UpdateMember(group.ID, member.ID, owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	current, err := s.Authenticate(token)
	if err != nil || current.Role != RoleViewer || !current.Active {
		t.Fatalf("role-only update: %+v %v", current, err)
	}
	if err := s.UpdateMember(group.ID, member.ID, owner, "", teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Authenticate(token); !errors.Is(err, ErrCredentials) {
		t.Fatalf("disabled session: %v", err)
	}
	if err := s.UpdateMember(group.ID, member.ID, owner, "", teamBool(true)); err != nil {
		t.Fatal(err)
	}
	current, _, err = s.Login(group.ID, "editor", "a-secure-passphrase")
	if err != nil || current.Role != RoleViewer {
		t.Fatalf("status-only update changed role: %+v %v", current, err)
	}
	if err := s.UpdateMember(group.ID, member.ID, owner, "", nil); !errors.Is(err, ErrInvalid) {
		t.Fatalf("empty update: %v", err)
	}
}

func TestLoginLockoutAndLogout(t *testing.T) {
	s, _, team, owner := fixture(t)
	_, invite, _ := s.Invite(team.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	_, token, err := s.Join(invite, "viewer", "成员", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Logout(token); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Authenticate(token); !errors.Is(err, ErrCredentials) {
		t.Fatalf("logout: %v", err)
	}
	for i := 0; i < 5; i++ {
		if _, _, err := s.Login(team.ID, "viewer", "incorrect-password"); !errors.Is(err, ErrCredentials) {
			t.Fatalf("failed login %d: %v", i, err)
		}
	}
	if _, _, err := s.Login(team.ID, "viewer", "a-secure-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("locked member logged in: %v", err)
	}
}

package team

import (
	"encoding/json"
	"errors"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
)

func TestAccountRegisterLoginAndSession(t *testing.T) {
	s, db, _, _ := fixture(t)
	user, token, err := s.Register("Alice", "爱丽丝", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if user.Login != "alice" || !user.Active {
		t.Fatalf("user: %+v", user)
	}
	if _, _, err := s.Register("ALICE", "重复", "a-secure-passphrase"); !errors.Is(err, ErrAccountTaken) {
		t.Fatalf("duplicate login: %v", err)
	}
	for _, invalid := range [][3]string{
		{"", "名称", "a-secure-passphrase"},
		{"bob", "", "a-secure-passphrase"},
		{"bob", "鲍勃", "short"},
	} {
		if _, _, err := s.Register(invalid[0], invalid[1], invalid[2]); !errors.Is(err, ErrInvalid) {
			t.Fatalf("invalid registration %v: %v", invalid, err)
		}
	}
	authed, err := s.AuthenticateAccount(token)
	if err != nil || authed.ID != user.ID {
		t.Fatalf("account session: %+v %v", authed, err)
	}
	if teams, err := s.AccountTeams(user.ID); err != nil || len(teams) != 0 {
		t.Fatalf("fresh account teams: %v %v", teams, err)
	}
	logged, loginToken, err := s.AccountLogin("alice", "a-secure-passphrase")
	if err != nil || logged.ID != user.ID {
		t.Fatalf("account login: %+v %v", logged, err)
	}
	if _, err := s.AuthenticateAccount(loginToken); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.AccountLogin("alice", "wrong-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("wrong password: %v", err)
	}
	if _, _, err := s.AccountLogin("nobody", "a-secure-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("unknown login: %v", err)
	}
	raw, _ := json.Marshal(user)
	if strings.Contains(string(raw), token) || strings.Contains(string(raw), "PasswordHash") || strings.Contains(string(raw), "a-secure-passphrase") {
		t.Fatalf("private fields leaked: %s", raw)
	}
	if err := s.AccountLogout(token); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AuthenticateAccount(token); !errors.Is(err, ErrCredentials) {
		t.Fatalf("logged out session alive: %v", err)
	}
	if _, err := s.AuthenticateAccount(loginToken); err != nil {
		t.Fatalf("unrelated session revoked: %v", err)
	}
	if err := db.Model(&model.TeamUser{}).Where("id = ?", user.ID).Update("active", false).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := s.AuthenticateAccount(loginToken); !errors.Is(err, ErrCredentials) {
		t.Fatalf("deactivated account alive: %v", err)
	}
	if _, _, err := s.AccountLogin("alice", "a-secure-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("deactivated account login: %v", err)
	}
}

func TestAccountLoginLockout(t *testing.T) {
	s, db, _, _ := fixture(t)
	user, _, err := s.Register("locked", "锁定", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	for attempt := 0; attempt < 5; attempt++ {
		if _, _, err := s.AccountLogin("locked", "wrong-passphrase"); !errors.Is(err, ErrCredentials) {
			t.Fatalf("attempt %d: %v", attempt, err)
		}
	}
	if _, _, err := s.AccountLogin("locked", "a-secure-passphrase"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("locked account accepted correct password: %v", err)
	}
	var stored model.TeamUser
	if err := db.First(&stored, "id = ?", user.ID).Error; err != nil {
		t.Fatal(err)
	}
	if stored.LockedUntil == nil || !stored.LockedUntil.After(time.Now()) {
		t.Fatalf("lock not recorded: %+v", stored)
	}
	if err := db.Model(&model.TeamUser{}).Where("id = ?", user.ID).Update("locked_until", time.Now().Add(-time.Minute)).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.AccountLogin("locked", "a-secure-passphrase"); err != nil {
		t.Fatalf("expired lock not cleared: %v", err)
	}
	var reset model.TeamUser
	if err := db.First(&reset, "id = ?", user.ID).Error; err != nil {
		t.Fatal(err)
	}
	if reset.LoginFailures != 0 || reset.LockedUntil != nil {
		t.Fatalf("failures not reset: %+v", reset)
	}
}

func TestAccountCreatesTeamAndEnters(t *testing.T) {
	s, db, _, owner := fixture(t)
	user, _, err := s.Register("creator", "创建者", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	created, member, token, err := s.CreateTeamForAccount(user.ID, "owner", "我的团队")
	if err != nil {
		t.Fatal(err)
	}
	if member.Role != RoleAdmin || member.UserID != user.ID || member.Login != "creator" || member.TeamID != created.ID {
		t.Fatalf("creator member: %+v", member)
	}
	var account model.TeamPointAccount
	if err := db.First(&account, "team_id = ?", created.ID).Error; err != nil || account.Balance != 0 {
		t.Fatalf("point account: %+v %v", account, err)
	}
	authed, err := s.Authenticate(token)
	if err != nil || authed.ID != member.ID {
		t.Fatalf("member session: %+v %v", authed, err)
	}
	teams, err := s.AccountTeams(user.ID)
	if err != nil || len(teams) != 1 || teams[0].TeamID != created.ID || teams[0].Role != RoleAdmin || !teams[0].Active {
		t.Fatalf("account teams: %v %v", teams, err)
	}
	if _, err := s.Members(created.ID, owner); err != nil {
		t.Fatalf("owner cannot manage account team: %v", err)
	}
	_, enterToken, err := s.EnterTeam(user.ID, created.ID)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := s.Authenticate(enterToken); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.EnterTeam(user.ID, "other-team"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("foreign enter: %v", err)
	}
	if _, _, _, err := s.CreateTeamForAccount(user.ID, "missing-workspace", "越权团队"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("missing workspace: %v", err)
	}
	if _, _, _, err := s.CreateTeamForAccount(user.ID, "owner", ""); !errors.Is(err, ErrInvalid) {
		t.Fatalf("empty name: %v", err)
	}
	if err := s.UpdateMember(created.ID, member.ID, owner, RoleAdmin, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.EnterTeam(user.ID, created.ID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("deactivated membership entered: %v", err)
	}
}

func TestAccountJoinsByInvitation(t *testing.T) {
	s, _, team, owner := fixture(t)
	user, _, err := s.Register("joiner", "加入者", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	_, invite, err := s.Invite(team.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := s.JoinAccount(user.ID, invite)
	if err != nil {
		t.Fatal(err)
	}
	if member.Role != RoleEditor || member.UserID != user.ID || member.Login != "joiner" {
		t.Fatalf("joined member: %+v", member)
	}
	if _, err := s.Authenticate(token); err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.Login(team.ID, "joiner", "a-secure-passphrase"); err != nil {
		t.Fatalf("member login with account password: %v", err)
	}
	second, secondInvite, err := s.Invite(team.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.JoinAccount(user.ID, secondInvite); !errors.Is(err, ErrAlreadyMember) {
		t.Fatalf("double join: %v", err)
	}
	var reused model.TeamInvitation
	if err := s.db.First(&reused, "id = ?", second.ID).Error; err != nil {
		t.Fatal(err)
	}
	if reused.UsedAt != nil {
		t.Fatal("rejected join consumed invitation")
	}
	if _, _, err := s.JoinAccount(user.ID, strings.Repeat("x", 43)); !errors.Is(err, ErrInvitation) {
		t.Fatalf("invalid invitation: %v", err)
	}
	teams, err := s.AccountTeams(user.ID)
	if err != nil || len(teams) != 1 || teams[0].TeamID != team.ID {
		t.Fatalf("account teams after join: %v %v", teams, err)
	}
}

func TestAccountJoinRejectsLoginCollisionWithoutConsumingInvitation(t *testing.T) {
	s, _, team, owner := fixture(t)
	if _, _, err := s.Join(func() string {
		_, value, err := s.Invite(team.ID, owner, RoleEditor, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		return value
	}(), "collide", "既有成员", "a-secure-passphrase"); err != nil {
		t.Fatal(err)
	}
	user, _, err := s.Register("collide", "新账号", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	_, invite, err := s.Invite(team.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.JoinAccount(user.ID, invite); !errors.Is(err, ErrLoginTaken) {
		t.Fatalf("login collision: %v", err)
	}
	other, _, err := s.Register("other", "其他账号", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := s.JoinAccount(other.ID, invite); err != nil {
		t.Fatalf("invitation consumed by rejected join: %v", err)
	}
}

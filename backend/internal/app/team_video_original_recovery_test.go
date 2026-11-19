package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"
)

func managedVideoRecoverySession(t *testing.T, f *managedRefundFixture) (string, *team.Generation) {
	t.Helper()
	if err := f.db.AutoMigrate(&model.TeamMember{}, &model.TeamSession{}); err != nil {
		t.Fatal(err)
	}
	token := strings.Repeat("v", 43)
	sum := sha256.Sum256([]byte(token))
	member := model.TeamMember{ID: f.charge.MemberID, TeamID: f.task.UserID, Login: "video-owner", DisplayName: "Video owner", PasswordHash: "synthetic", Role: "editor", Active: true}
	session := model.TeamSession{SecretHash: fmt.Sprintf("%x", sum), MemberID: member.ID, ExpiresAt: time.Now().Add(time.Hour)}
	for _, row := range []any{&member, &session} {
		if err := f.db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	return token, team.NewGeneration(f.db, nil, f.svc.taskDomain())
}

func TestTeamVideoManualRecoveryPreservesOriginalOperation(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "reserved", false)
	token, service := managedVideoRecoverySession(t, f)
	status, err := service.RecoverOriginalMedia(f.base, token, f.task.ID)
	if err != nil {
		t.Fatal(err)
	}
	if status.Charge.ID != f.charge.ID || status.Charge.TaskID != f.task.ID || status.Charge.RouteRun != f.charge.RouteRun {
		t.Fatalf("recovery changed charge or route: %+v", status.Charge)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.gets) == 0 || f.gets[0] != "original-ref-0001" || len(f.posts) != 1 || f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
		t.Fatalf("recovery did not preserve original request: gets=%v posts=%v", f.gets, f.posts)
	}
	f.checkCharge(t, "reserved", 90)
	var count int64
	if err := f.db.Model(&model.TeamGenerationCharge{}).Count(&count).Error; err != nil || count != 1 {
		t.Fatalf("recovery created a charge: count=%d err=%v", count, err)
	}
}

func TestTeamVideoRecoveryRechecksAuthorizationAndRouteBeforeSend(t *testing.T) {
	for _, change := range []string{"member-revoked", "session-revoked", "route-changed"} {
		t.Run(change, func(t *testing.T) {
			f := newManagedRefundFixture(t, "video", "reserved", false)
			token, service := managedVideoRecoverySession(t, f)
			entered, release := make(chan struct{}), make(chan struct{})
			var once sync.Once
			f.mu.Lock()
			f.beforeGet = func() { once.Do(func() { close(entered); <-release }) }
			f.mu.Unlock()
			finished := make(chan error, 1)
			go func() {
				_, err := service.RecoverOriginalMedia(f.base, token, f.task.ID)
				finished <- err
			}()
			select {
			case <-entered:
			case <-time.After(10 * time.Second):
				close(release)
				t.Fatal("original task was not queried")
			}
			var err error
			switch change {
			case "member-revoked":
				err = f.db.Model(&model.TeamMember{}).Where("id = ?", f.charge.MemberID).Update("active", false).Error
			case "session-revoked":
				err = f.db.Where("member_id = ?", f.charge.MemberID).Delete(&model.TeamSession{}).Error
			case "route-changed":
				err = f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("route_run", f.task.RouteRun+1).Error
			}
			close(release)
			if err != nil {
				t.Fatal(err)
			}
			select {
			case <-finished:
			case <-time.After(10 * time.Second):
				t.Fatal("recovery did not finish")
			}
			f.mu.Lock()
			posts := len(f.posts)
			f.mu.Unlock()
			if posts != 0 {
				t.Fatalf("recovery sent after %s", change)
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}

func TestTeamVideoRecoveryBackoffDoesNotChangeAnotherRoute(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "reserved", false)
	next := time.Now().Add(time.Hour).UTC()
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("next_poll_at", next).Error; err != nil {
		t.Fatal(err)
	}
	store := localtask.NewStore(f.svc.repo).(interface {
		ResetRecoveryBackoffForRoute(string, string, int) error
	})
	if err := store.ResetRecoveryBackoffForRoute(f.task.UserID, f.task.ID, f.task.RouteRun+1); err == nil {
		t.Fatal("another route cleared the original backoff")
	}
	var current model.Task
	if err := f.db.First(&current, "id = ?", f.task.ID).Error; err != nil || current.NextPollAt == nil {
		t.Fatalf("backoff changed on stale route: %v", err)
	}
	if err := store.ResetRecoveryBackoffForRoute(f.task.UserID, f.task.ID, f.task.RouteRun); err != nil {
		t.Fatal(err)
	}
	current = model.Task{}
	if err := f.db.First(&current, "id = ?", f.task.ID).Error; err != nil || current.NextPollAt != nil {
		t.Fatalf("original route backoff not cleared: %v", err)
	}
}

func TestTeamVideoRecoveryRejectsRefundedOperation(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "refunded", false)
	token, service := managedVideoRecoverySession(t, f)
	if _, err := service.RecoverOriginalMedia(f.base, token, f.task.ID); err == nil {
		t.Fatal("refunded operation was accepted")
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.posts) != 0 || len(f.gets) != 0 {
		t.Fatal("refunded operation reached the provider")
	}
	f.checkCharge(t, "refunded", 100)
}

func TestTeamVideoRecoveryRejectsWrongActorAndTask(t *testing.T) {
	f := newManagedRefundFixture(t, "video", "reserved", false)
	token, service := managedVideoRecoverySession(t, f)
	if err := f.db.Model(&model.TeamMember{}).Where("id = ?", f.charge.MemberID).Update("role", "viewer").Error; err != nil {
		t.Fatal(err)
	}
	if _, err := service.RecoverOriginalMedia(context.Background(), token, f.task.ID); err == nil {
		t.Fatal("viewer recovered a paid task")
	}
	if _, err := service.RecoverOriginalMedia(context.Background(), token, "other-task"); err == nil {
		t.Fatal("unknown task was accepted")
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	if len(f.posts) != 0 || len(f.gets) != 0 {
		t.Fatal("unauthorized request reached the provider")
	}
}

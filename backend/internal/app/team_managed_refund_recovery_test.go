package app

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/team"
)

type managedRefundFixture struct {
	svc        *Service
	db         *gorm.DB
	task       model.Task
	charge     model.TeamGenerationCharge
	body       []byte
	base       context.Context
	mu         sync.Mutex
	gets       []string
	posts      []string
	postBodies [][]byte
	accepted   bool
	beforeGet  func()
	entered    chan struct{}
	release    chan struct{}
}

func newManagedRefundFixture(t *testing.T, kind, chargeStatus string, block bool) *managedRefundFixture {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := &managedRefundFixture{}
	if block {
		f.entered, f.release = make(chan struct{}), make(chan struct{})
	}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			ref := strings.TrimPrefix(r.URL.Path, "/v1/media/tasks/")
			f.mu.Lock()
			f.gets = append(f.gets, ref)
			accepted, beforeGet := f.accepted, f.beforeGet
			f.mu.Unlock()
			if beforeGet != nil {
				beforeGet()
			}
			if !accepted {
				managedNotFound(w)
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": kind, "status": "in_progress", "outputs": []any{}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			body, _ := io.ReadAll(r.Body)
			f.mu.Lock()
			f.posts = append(f.posts, r.Header.Get("Idempotency-Key"))
			f.postBodies = append(f.postBodies, body)
			f.mu.Unlock()
			if f.entered != nil {
				close(f.entered)
				<-f.release
			}
			f.mu.Lock()
			f.accepted = true
			f.mu.Unlock()
			w.WriteHeader(http.StatusAccepted)
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": r.Header.Get("Idempotency-Key"), "media_type": kind, "status": "queued", "outputs": []any{}})
		default:
			t.Errorf("unexpected request: %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	f.svc, f.db, f.task, _ = managedMissingImageFixture(t, server.URL)
	f.task.Type = "canvas_" + kind
	f.task.InputJSON = `{"mode":"` + kind + `","config":{"channelId":"beeftv"}}`
	if err := f.db.Save(&f.task).Error; err != nil {
		t.Fatal(err)
	}
	attempt, err := f.svc.repo.LatestRouteAttempt(f.task.ID)
	if err != nil {
		t.Fatal(err)
	}
	row, err := f.svc.repo.ImageSubmission(attempt.ID, f.task.ID, f.task.UserID)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := f.svc.imageSubmissionWire(row)
	if err != nil {
		t.Fatal(err)
	}
	f.body = []byte(`{"task_ref":"original-ref-0001","media_type":"` + kind + `","model":"fixture-model","operation":"generate","input":{"prompt":"fixture"}}`)
	wire.MediaType, wire.Body = kind, f.body
	raw, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	row.RequestCipher, err = f.svc.encryptSettingSecret(string(raw))
	if err != nil {
		t.Fatal(err)
	}
	row.QueryCipher = ""
	if err := f.db.Save(row).Error; err != nil {
		t.Fatal(err)
	}
	if chargeStatus != "personal" {
		f.charge = model.TeamGenerationCharge{ID: "charge", TeamID: f.task.UserID, MemberID: "member", OperationID: "operation", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: f.task.ID, RouteRun: f.task.RouteRun, Status: "reserved", Kind: kind, ModelKey: "fixture::model", Resolution: "fixture", Points: 10}
		for _, value := range []any{&model.Team{ID: f.task.UserID, WorkspaceID: "owner", Name: "fixture"}, &model.TeamPointAccount{TeamID: f.task.UserID, Balance: 90}, &f.charge} {
			if err := f.db.Create(value).Error; err != nil {
				t.Fatal(err)
			}
		}
		if chargeStatus == "refunded" {
			if err := f.refund(); err != nil {
				t.Fatalf("prepare refund: %v", err)
			}
		}
	}
	f.base = generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: server.URL})
	return f
}

func (f *managedRefundFixture) refund() error {
	_, err := team.New(f.db).ResolveGeneration(f.task.UserID, f.charge.ID, team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review")
	return err
}

func (f *managedRefundFixture) recover() error {
	ctx := localtask.WithManualRecovery(f.base)
	if f.charge.ID != "" {
		if err := f.db.AutoMigrate(&model.TeamMember{}, &model.TeamSession{}); err != nil {
			return err
		}
		member := model.TeamMember{ID: f.charge.MemberID, TeamID: f.task.UserID, Login: "fixture-recovery", DisplayName: "fixture", PasswordHash: "synthetic", Role: "editor", Active: true}
		session := model.TeamSession{SecretHash: "synthetic-recovery-session", MemberID: member.ID, ExpiresAt: time.Now().Add(time.Hour)}
		for _, row := range []any{&member, &session} {
			if err := f.db.Create(row).Error; err != nil {
				return err
			}
		}
		ctx = localtask.WithTeamManualRecovery(ctx, f.task.UserID, f.task.ID, f.charge.ID, member.ID, session.SecretHash, f.task.RouteRun)
	}
	ctx, cancel := context.WithTimeout(ctx, 10*time.Second)
	defer cancel()
	_, err := f.svc.RecoverTask(ctx, f.task.UserID, f.task.ID)
	return err
}

func (f *managedRefundFixture) checkCharge(t *testing.T, status string, balance int64) {
	t.Helper()
	var charge model.TeamGenerationCharge
	var account model.TeamPointAccount
	if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.First(&account, "team_id = ?", f.task.UserID).Error; err != nil {
		t.Fatal(err)
	}
	if charge.Status != status || account.Balance != balance {
		t.Errorf("charge=%s balance=%d, want %s and %d", charge.Status, account.Balance, status, balance)
	}
}

func TestManagedRefundRecoveryContract(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		for _, status := range []string{"refunded", "reserved", "personal"} {
			t.Run(kind+"/"+status, func(t *testing.T) {
				f := newManagedRefundFixture(t, kind, status, false)
				err := f.recover()
				f.mu.Lock()
				defer f.mu.Unlock()
				if len(f.gets) == 0 || f.gets[0] != "original-ref-0001" {
					t.Errorf("original task was not queried: %v (recovery error: %v)", f.gets, err)
				}
				if status == "refunded" {
					if len(f.posts) != 0 {
						t.Errorf("refunded task posted %d times", len(f.posts))
					}
					f.checkCharge(t, "refunded", 100)
					return
				}
				if err != nil {
					t.Errorf("recovery failed: %v", err)
				}
				if len(f.posts) != 1 {
					t.Errorf("original request posts=%d, want 1", len(f.posts))
				} else if f.posts[0] != "original-ref-0001" || !bytes.Equal(f.postBodies[0], f.body) {
					t.Error("recovery changed the original idempotency key or frozen body")
				}
				if status == "reserved" {
					f.checkCharge(t, "reserved", 90)
				}
			})
		}
	}
}

func TestManagedRegisteredSendFencesCancelledRefund(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			f := newManagedRefundFixture(t, kind, "reserved", false)
			expires := time.Now().Add(time.Minute)
			if err := f.db.Model(&model.ImageSubmission{}).Where("task_id = ? AND user_id = ?", f.task.ID, f.task.UserID).
				Updates(map[string]any{"team_send_token": "fixture-send", "team_send_expires_at": expires}).Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.Model(&model.Task{}).Where("id = ? AND user_id = ?", f.task.ID, f.task.UserID).
				Updates(map[string]any{"status": model.TaskStatusCancelled, "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
				t.Fatal(err)
			}
			err := f.refund()
			if !errors.Is(err, team.ErrGenerationReview) {
				t.Errorf("refund during registered send: %v", err)
			}
			f.checkCharge(t, "reserved", 90)
		})
	}
}

func TestManagedInFlightRecoveryFencesRefund(t *testing.T) {
	for _, kind := range []string{"image", "video", "audio"} {
		t.Run(kind, func(t *testing.T) {
			f := newManagedRefundFixture(t, kind, "reserved", true)
			done := make(chan error, 1)
			go func() { done <- f.recover() }()
			select {
			case <-f.entered:
			case err := <-done:
				t.Fatalf("recovery did not send original request: %v", err)
			case <-time.After(8 * time.Second):
				close(f.release)
				<-done
				t.Fatal("timed out waiting for fake upstream")
			}
			defer func() {
				close(f.release)
				if err := <-done; err != nil {
					t.Errorf("recovery after upstream release: %v", err)
				}
			}()
			var row model.ImageSubmission
			if err := f.db.First(&row, "task_id = ? AND user_id = ?", f.task.ID, f.task.UserID).Error; err != nil {
				t.Fatal(err)
			}
			if row.SendCount < 2 || row.TeamSendToken == "" || row.TeamSendExpiresAt == nil || !row.TeamSendExpiresAt.After(time.Now()) {
				t.Errorf("in-flight recovery is not registered: send_count=%d token_present=%t active=%t", row.SendCount, row.TeamSendToken != "", row.TeamSendExpiresAt != nil && row.TeamSendExpiresAt.After(time.Now()))
			}
			refundErr := f.refund()
			f.checkCharge(t, "reserved", 90)
			if !errors.Is(refundErr, team.ErrGenerationReview) {
				t.Errorf("refund during registered send: %v", refundErr)
			}
		})
	}
}

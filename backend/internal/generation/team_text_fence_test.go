package generation

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

type textFenceFixture struct {
	db     *gorm.DB
	dsn    string
	repo   *repository.Repository
	input  Input
	charge model.TeamGenerationCharge
	ctx    context.Context
}

type textFixtureValidator struct{}

func (textFixtureValidator) ValidateStoryboardSkillSendTx(context.Context, *gorm.DB, model.TeamGenerationCharge, model.Task, string) error {
	return ErrTeamTextFence
}

func (textFixtureValidator) ValidateTeamTextReferenceSendTx(_ context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, task model.Task, key string) error {
	if tx == nil || tx.Statement == nil || key != "team-text:fixture" || task.ID != charge.TaskID || task.UserID != charge.TeamID {
		return ErrTeamTextFence
	}
	if _, ok := tx.Statement.ConnPool.(gorm.TxCommitter); !ok {
		return ErrTeamTextFence
	}
	return nil
}

func newTextFenceFixture(t *testing.T, target string) *textFenceFixture {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	path := filepath.ToSlash(filepath.Join(t.TempDir(), "fixture.sqlite"))
	dsn := path + "?_busy_timeout=5000&_journal_mode=WAL"
	db, err := gorm.Open(sqlite.Open(dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = sqlDB.Close() })
	if err := db.AutoMigrate(&model.Team{}, &model.TeamPointAccount{}, &model.TeamGenerationCharge{}, &model.TeamTextSubmission{}, &model.TeamCanvasStoryboardRun{}, &model.Task{}, &model.RouteAttempt{}, &model.ApiCallLog{}); err != nil {
		t.Fatal(err)
	}
	input := Input{Mode: "text", Prompt: "测试文本", Config: Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: target, APIKey: "fixture-key", Model: "model", Count: "1"}, Metadata: map[string]any{"nodeId": "node", "source": "canvas"}}
	charge := model.TeamGenerationCharge{ID: "charge", TeamID: "team", MemberID: "member", OperationID: "op", RequestHash: "hash", CanvasID: "canvas", NodeID: "node", TaskID: "task", RouteRun: 1, Status: "reserved", Kind: "text", ModelKey: "fixture::model", Points: 7, RateRevision: 1, ConfigRevision: 1, CanvasRevision: 1}
	snapshot, err := NewTeamTextSubmission(input, charge.ModelKey, 100)
	if err != nil {
		t.Fatal(err)
	}
	snapshot.TaskID, snapshot.TeamID, snapshot.ChargeID, snapshot.RouteRun = charge.TaskID, charge.TeamID, charge.ID, charge.RouteRun
	snapshot.ChargeFingerprint = model.TeamGenerationChargeFingerprint(charge)
	operationKey := "team-text:fixture"
	for _, row := range []any{&model.Team{ID: charge.TeamID, WorkspaceID: "owner", Name: "fixture"}, &model.TeamPointAccount{TeamID: charge.TeamID, Balance: 10}, &model.Task{ID: charge.TaskID, UserID: charge.TeamID, ProjectID: charge.CanvasID, Type: "canvas_text", Status: model.TaskStatusRunning, RouteRun: charge.RouteRun, ClientOperationID: &operationKey}, &charge, &snapshot} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	ctx := WithRuntime(context.Background(), Runtime{Call: CallMeta{UserID: charge.TeamID, TaskID: charge.TaskID, ProjectID: charge.CanvasID, TaskType: "canvas_text", RequestKind: "create"}, StoryboardSkills: textFixtureValidator{}})
	return &textFenceFixture{db: db, dsn: dsn, repo: repository.New(db), input: input, charge: charge, ctx: ctx}
}

func (f *textFenceFixture) request(t *testing.T, prompt string, maxTokens int) *http.Request {
	t.Helper()
	body := map[string]any{"model": "model", "messages": []map[string]any{{"role": "user", "content": prompt}}, "max_tokens": maxTokens}
	req, err := newJSONRequest(f.ctx, http.MethodPost, APIURL(f.input.Config.BaseURL, ChatCompletionsPath), f.input.Config, body)
	if err != nil {
		t.Fatal(err)
	}
	return req
}

func (f *textFenceFixture) submission(t *testing.T) model.TeamTextSubmission {
	t.Helper()
	var row model.TeamTextSubmission
	if err := f.db.First(&row, "task_id = ?", f.charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	return row
}

func TestTeamTextFenceRejectsTamperingAndDuplicateSend(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"结果"}}]}`))
	}))
	defer server.Close()
	fixture := newTextFenceFixture(t, server.URL)
	changed := fixture.input
	changed.Prompt = "篡改"
	if handled, err := PrepareTeamTextInput(fixture.ctx, fixture.repo, &changed); !handled || !errors.Is(err, ErrTeamTextFence) {
		t.Fatalf("tampered input: %t %v", handled, err)
	}
	wrongHeader := fixture.request(t, "测试文本", 100)
	wrongHeader.Header.Set("Authorization", "Bearer different-fixture-key")
	wrongTarget := fixture.request(t, "测试文本", 100)
	wrongTarget.URL.Path = "/v1/other"
	for _, req := range []*http.Request{fixture.request(t, "篡改", 100), fixture.request(t, "测试文本", 101), wrongHeader, wrongTarget} {
		handled, _, _, err := InterceptTeamText(req, fixture.repo, nil)
		if !handled || !errors.Is(err, ErrTeamTextFence) {
			t.Fatalf("tampered wire: %t %v", handled, err)
		}
	}
	if calls.Load() != 0 || fixture.submission(t).State != model.TeamTextReady {
		t.Fatal("tampering reached upstream or changed the fence")
	}
	input := fixture.input
	if handled, err := PrepareTeamTextInput(fixture.ctx, fixture.repo, &input); !handled || err != nil || input.MaxOutputTokens != 100 || input.StreamText {
		t.Fatalf("prepare: %t %+v %v", handled, input, err)
	}
	handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), fixture.repo, nil)
	if !handled || err != nil || calls.Load() != 1 {
		t.Fatalf("send: %t %v calls=%d", handled, err, calls.Load())
	}
	row := fixture.submission(t)
	var result map[string]any
	if row.State != model.TeamTextReceived || json.Unmarshal([]byte(row.ResultJSON), &result) != nil || result["text"] != "结果" {
		t.Fatalf("durable result: %+v", row)
	}
	if handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), fixture.repo, nil); !handled || !errors.Is(err, ErrTeamTextFence) || calls.Load() != 1 {
		t.Fatalf("duplicate send: %t %v calls=%d", handled, err, calls.Load())
	}
}

func TestTeamTextFenceCancellationAndRestartRemainUncertain(t *testing.T) {
	entered := make(chan struct{})
	release := make(chan struct{})
	var releaseOnce sync.Once
	releaseSend := func() { releaseOnce.Do(func() { close(release) }) }
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		close(entered)
		<-release
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"结果"}}]}`))
	}))
	fixture := newTextFenceFixture(t, server.URL)
	ctx, cancel := context.WithCancel(fixture.ctx)
	defer func() { cancel(); releaseSend(); server.Close() }()
	req := fixture.request(t, "测试文本", 100).WithContext(ctx)
	done := make(chan error, 1)
	go func() {
		_, _, _, err := InterceptTeamText(req, fixture.repo, nil)
		done <- err
	}()
	<-entered
	if err := fixture.db.Model(&model.Task{}).Where("id = ?", fixture.charge.TaskID).Update("status", model.TaskStatusCancelled).Error; err != nil {
		t.Fatal(err)
	}
	blocked, err := TeamTextRefundBlocked(fixture.db, fixture.charge)
	if err != nil || !blocked {
		t.Fatalf("in-flight refund not blocked: %t %v", blocked, err)
	}
	cancel()
	if err := <-done; err == nil {
		t.Fatal("cancelled request unexpectedly succeeded")
	}
	releaseSend()
	row := fixture.submission(t)
	if row.State != model.TeamTextUnknown {
		t.Fatalf("cancelled dispatch state = %s", row.State)
	}
	connection, err := fixture.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := connection.Close(); err != nil {
		t.Fatal(err)
	}
	reopenedDB, err := gorm.Open(sqlite.Open(fixture.dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	reopenedConnection, err := reopenedDB.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = reopenedConnection.Close() })
	reopened := repository.New(reopenedDB)
	blocked, err = TeamTextRefundBlocked(reopened.DB(), fixture.charge)
	if err != nil || !blocked {
		t.Fatalf("uncertain refund after reopening = %t %v", blocked, err)
	}
	if handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), reopened, nil); !handled || !errors.Is(err, ErrTeamTextFence) {
		t.Fatalf("uncertain resend = %t %v", handled, err)
	}
}

func TestTeamTextFenceInterruptedSendSurvivesReopen(t *testing.T) {
	var calls atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { calls.Add(1) }))
	defer server.Close()
	fixture := newTextFenceFixture(t, server.URL)
	if err := fixture.db.Model(&model.TeamTextSubmission{}).Where("task_id = ?", fixture.charge.TaskID).Updates(map[string]any{"state": model.TeamTextSending, "send_token": "interrupted"}).Error; err != nil {
		t.Fatal(err)
	}
	connection, err := fixture.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := connection.Close(); err != nil {
		t.Fatal(err)
	}
	reopenedDB, err := gorm.Open(sqlite.Open(fixture.dsn), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	reopenedConnection, err := reopenedDB.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = reopenedConnection.Close() })
	var row model.TeamTextSubmission
	if err := reopenedDB.First(&row, "task_id = ?", fixture.charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	blocked, err := TeamTextRefundBlocked(reopenedDB, fixture.charge)
	if row.State != model.TeamTextSending || err != nil || !blocked {
		t.Fatalf("interrupted send after reopen: state=%s blocked=%t err=%v", row.State, blocked, err)
	}
	if handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), repository.New(reopenedDB), nil); !handled || !errors.Is(err, ErrTeamTextFence) || calls.Load() != 0 {
		t.Fatalf("interrupted resend: handled=%t err=%v calls=%d", handled, err, calls.Load())
	}
}

type testStoryboardSendValidator struct {
	calls int
	deny  bool
}

func (v *testStoryboardSendValidator) ValidateStoryboardSkillSendTx(_ context.Context, tx *gorm.DB, _ model.TeamGenerationCharge, task model.Task, key string) error {
	v.calls++
	if _, ok := tx.Statement.ConnPool.(gorm.TxCommitter); !ok || key != "team-storyboard:fixture" {
		return errors.New("validator did not receive the transaction and persisted key")
	}
	var submission model.TeamTextSubmission
	if err := tx.First(&submission, "task_id = ?", task.ID).Error; err != nil || submission.State != model.TeamTextReady {
		return errors.New("submission was not ready during validation")
	}
	if v.deny {
		return errors.New("synthetic revocation")
	}
	return nil
}

func TestStoryboardSendAdmissionFailsClosedAndUsesClaimTransaction(t *testing.T) {
	for _, item := range []struct {
		name       string
		run        bool
		validator  bool
		deny       bool
		wantSent   bool
		wantChecks int
	}{
		{name: "missing validator", run: true},
		{name: "missing run", validator: true},
		{name: "revoked", run: true, validator: true, deny: true, wantChecks: 1},
		{name: "valid", run: true, validator: true, wantSent: true, wantChecks: 1},
	} {
		t.Run(item.name, func(t *testing.T) {
			var calls atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
				calls.Add(1)
				_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"fixture"}}]}`))
			}))
			defer server.Close()
			fixture := newTextFenceFixture(t, server.URL)
			if err := fixture.db.Model(&model.Task{}).Where("id = ?", fixture.charge.TaskID).Update("client_operation_id", "team-storyboard:fixture").Error; err != nil {
				t.Fatal(err)
			}
			if item.run {
				run := model.TeamCanvasStoryboardRun{ID: "run", TeamID: fixture.charge.TeamID, MemberID: fixture.charge.MemberID, OperationID: fixture.charge.OperationID, CanvasID: fixture.charge.CanvasID, NodeID: fixture.charge.NodeID, CanvasRevision: 1, ContextHash: "context", RowsHash: "rows", ChargeID: fixture.charge.ID, TaskID: fixture.charge.TaskID}
				if err := fixture.db.Create(&run).Error; err != nil {
					t.Fatal(err)
				}
			}
			validator := &testStoryboardSendValidator{deny: item.deny}
			if item.validator {
				runtime, _ := RuntimeFromContext(fixture.ctx)
				runtime.StoryboardSkills = validator
				fixture.ctx = WithRuntime(fixture.ctx, runtime)
			}
			handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), fixture.repo, nil)
			if !handled || (err == nil) != item.wantSent || (calls.Load() == 1) != item.wantSent || validator.calls != item.wantChecks {
				t.Fatalf("handled=%t err=%v sends=%d checks=%d", handled, err, calls.Load(), validator.calls)
			}
			if !item.wantSent && fixture.submission(t).State != model.TeamTextReady {
				t.Fatal("rejected claim mutated submission")
			}
		})
	}
}

func TestTeamTextFenceProvenNoConnectionCanRefund(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("unexpected request") }))
	fixture := newTextFenceFixture(t, server.URL)
	server.Close()
	handled, _, _, err := InterceptTeamText(fixture.request(t, "测试文本", 100), fixture.repo, nil)
	if !handled || err == nil {
		t.Fatalf("closed local endpoint: %t %v", handled, err)
	}
	row := fixture.submission(t)
	blocked, checkErr := TeamTextRefundBlocked(fixture.db, fixture.charge)
	if row.State != model.TeamTextNotSent || checkErr != nil || blocked {
		t.Fatalf("not-sent state=%s blocked=%t err=%v request=%s", row.State, blocked, checkErr, fmt.Sprint(err))
	}
}

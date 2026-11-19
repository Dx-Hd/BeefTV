package app

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/http/httptest"
	"net/textproto"
	"sync/atomic"
	"testing"
	"time"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
	"infinite-canvas/backend/internal/taskruntime"
	"infinite-canvas/backend/internal/team"
)

type teamImageRecoveryFixture struct {
	service *Service
	db      *gorm.DB
	task    model.Task
	row     *model.ImageSubmission
	charge  model.TeamGenerationCharge
	team    *team.Service
	server  *httptest.Server
	body    []byte
	key     string
	hits    atomic.Int32
}

func newTeamImageRecoveryFixture(t *testing.T) *teamImageRecoveryFixture {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	s, db, task, row, _ := imageSubmissionFixture(t, false)
	f := &teamImageRecoveryFixture{service: s, db: db, task: task, row: row, team: team.New(db)}
	f.body = []byte(`{"model":"gpt-image-2","prompt":"a boat","n":1,"size":"1024x1024","quality":"standard"}`)
	f.server = httptest.NewTLSServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		f.hits.Add(1)
		actual, _ := io.ReadAll(r.Body)
		if r.Method != http.MethodPost || !bytes.Equal(actual, f.body) || r.Header.Get("Idempotency-Key") != f.key {
			t.Error("recovery changed the frozen request or key")
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"YQ=="}]}`))
	}))
	t.Cleanup(f.server.Close)
	plain, err := s.decryptSettingSecret(row.RequestCipher)
	if err != nil {
		t.Fatal(err)
	}
	var wire imageWireRequest
	if err := json.Unmarshal([]byte(plain), &wire); err != nil {
		t.Fatal(err)
	}
	wire.URL, wire.Body = f.server.URL+"/v1/images/generations", f.body
	f.key = wire.Header.Get("Idempotency-Key")
	encoded, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	row.RequestCipher, err = s.encryptSettingSecret(string(encoded))
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Save(row).Error; err != nil {
		t.Fatal(err)
	}
	pinImageRecoveryChannel(t, s, db, row)
	f.charge = model.TeamGenerationCharge{ID: "charge", TeamID: task.UserID, MemberID: "member", OperationID: "operation", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: "image", ModelKey: "original-image-channel::gpt-image-2", Resolution: "1024x1024", Quality: "standard", Points: 8}
	for _, value := range []any{&model.Team{ID: task.UserID, WorkspaceID: "owner", Name: "team"}, &model.TeamPointAccount{TeamID: task.UserID}, &f.charge} {
		if err := db.Create(value).Error; err != nil {
			t.Fatal(err)
		}
	}
	f.task.InputJSON = `{"mode":"image","prompt":"a boat","config":{"model":"gpt-image-2","interfaceType":"openai-image","size":"1024x1024","quality":"standard","count":"1"}}`
	if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", f.task.InputJSON).Error; err != nil {
		t.Fatal(err)
	}
	return f
}

func (f *teamImageRecoveryFixture) failed(t *testing.T) model.Task {
	t.Helper()
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": "submission_unknown", "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(f.row).Update("send_count", 1).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.service.repo.ClaimFailedTaskProviderRecovery(f.task.ID, f.task.UserID, "manual-recovery:fixture", time.Minute); err != nil {
		t.Fatal(err)
	}
	task, err := f.service.repo.Task(f.task.ID)
	if err != nil {
		t.Fatal(err)
	}
	return *task
}

func (f *teamImageRecoveryFixture) send(req *http.Request, admit func() error) ([]byte, string, error) {
	if err := admit(); err != nil {
		return nil, "", err
	}
	resp, err := f.server.Client().Do(req)
	if err != nil {
		return nil, "", err
	}
	defer resp.Body.Close()
	data, err := io.ReadAll(resp.Body)
	return data, resp.Header.Get("Content-Type"), err
}

func (f *teamImageRecoveryFixture) refund() error {
	_, err := f.team.ResolveGeneration(f.task.UserID, f.charge.ID, team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review")
	return err
}

func TestTeamImageRefundedRecoveryDoesNotPost(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": "submission_unknown", "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.refund(); err != nil {
		t.Fatal(err)
	}
	task := f.failed(t)
	_, _, _ = f.service.failedImageResultWith(context.Background(), task, f.send)
	if f.hits.Load() != 0 {
		t.Fatal("refunded team image was posted to the upstream")
	}
}

func TestTeamImageProviderRefundBeforeReconciliationDoesNotPost(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("beef_billing_state", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, f.send, noImageWait); err == nil || f.hits.Load() != 0 {
		t.Fatalf("provider-refunded task was posted before team reconciliation: err=%v hits=%d", err, f.hits.Load())
	}
}

func TestTeamImageRefundedReceiptRecoveryDoesNotPost(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": "submission_unknown", "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.refund(); err != nil {
		t.Fatal(err)
	}
	task := f.failed(t)
	body, err := json.Marshal(map[string]any{"data": []map[string]string{{"url": f.server.URL + "/original.png"}}})
	if err != nil {
		t.Fatal(err)
	}
	receipt := model.ApiCallLog{ID: "receipt", UserID: task.UserID, TaskID: task.ID, Capability: "image", RequestKind: "create", Method: "POST", Path: "/v1/images/generations", APIFormat: "openai", Status: model.ApiCallStatusSucceeded, StatusCode: 200, ResponseBody: string(body)}
	if err := f.db.Create(&receipt).Error; err != nil {
		t.Fatal(err)
	}
	result, outcome, err := f.service.failedImageResultWith(context.Background(), task, f.send)
	if err != nil || outcome != "" || len(result) == 0 || f.hits.Load() != 0 {
		t.Fatalf("original receipt recovery: outcome=%q err=%v hits=%d", outcome, err, f.hits.Load())
	}
}

func TestTeamImageRecoverySendFencesRefund(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	task := f.failed(t)
	var refundErr error
	result, outcome, err := f.service.failedImageResultWith(context.Background(), task, func(req *http.Request, admit func() error) ([]byte, string, error) {
		if err := admit(); err != nil {
			return nil, "", err
		}
		refundErr = f.refund()
		return f.send(req, func() error { return nil })
	})
	if !errors.Is(refundErr, team.ErrGenerationReview) {
		t.Fatalf("refund during an admitted send was not fenced: %v", refundErr)
	}
	if err != nil || outcome != "" || len(result) == 0 || f.hits.Load() != 1 {
		t.Fatalf("valid original recovery failed: outcome=%q err=%v hits=%d", outcome, err, f.hits.Load())
	}
}

func TestTeamImageUnsentRecoveryChecksChannel(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(&model.ModelChannel{}).Where("id = ?", "original-image-channel").Update("enabled", false).Error; err != nil {
		t.Fatal(err)
	}
	f.task.Attempts = 2
	_, _, _ = f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, f.send, noImageWait)
	if f.hits.Load() != 0 {
		t.Fatal("unsent team recovery posted after the original channel was disabled")
	}
}

func TestTeamImageCancelledSendFencesConcurrentRefund(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	admitted, proceed := make(chan struct{}), make(chan struct{})
	done := make(chan error, 1)
	go func() {
		_, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(req *http.Request, admit func() error) ([]byte, string, error) {
			if err := admit(); err != nil {
				return nil, "", err
			}
			close(admitted)
			<-proceed
			return f.send(req, func() error { return nil })
		}, noImageWait)
		done <- err
	}()
	select {
	case <-admitted:
	case err := <-done:
		t.Fatalf("send was not admitted: %v", err)
	case <-time.After(5 * time.Second):
		t.Fatal("send admission timed out")
	}
	cancelled, err := f.service.repo.CancelTaskIfStatus(f.task.UserID, f.task.ID, model.TaskStatusRunning, time.Now())
	if err != nil || !cancelled {
		close(proceed)
		t.Fatalf("cancel: %v", err)
	}
	refundErr := f.refund()
	close(proceed)
	if err := <-done; err != nil {
		t.Fatalf("fake send failed: %v", err)
	}
	if !errors.Is(refundErr, team.ErrGenerationReview) || f.hits.Load() != 1 {
		t.Fatalf("refund crossed active send: refund=%v hits=%d", refundErr, f.hits.Load())
	}
}

func TestTeamImageInFlightDefersAutomaticRefund(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	_, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(req *http.Request, admit func() error) ([]byte, string, error) {
		if err := admit(); err != nil {
			return nil, "", err
		}
		cancelled, err := f.service.repo.CancelTaskIfStatus(f.task.UserID, f.task.ID, model.TaskStatusRunning, time.Now())
		if err != nil || !cancelled {
			return nil, "", errors.New("could not cancel admitted task")
		}
		if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("beef_billing_state", "refunded").Error; err != nil {
			return nil, "", err
		}
		if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
			return nil, "", err
		}
		var charge model.TeamGenerationCharge
		if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
			return nil, "", err
		}
		if charge.Status != "reserved" {
			t.Errorf("automatic reconciliation refunded an in-flight send: %s", charge.Status)
		}
		return f.send(req, func() error { return nil })
	}, noImageWait)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
		t.Fatal(err)
	}
	if charge.Status != "refunded" || f.hits.Load() != 1 {
		t.Fatalf("refund was not reconciled after send: status=%s hits=%d", charge.Status, f.hits.Load())
	}
}

func sendWithoutConnection(t *testing.T, f *teamImageRecoveryFixture) error {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	address := listener.Addr().String()
	if err := listener.Close(); err != nil {
		t.Fatal(err)
	}
	observed := false
	var transportErr error
	_, _, _ = f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(req *http.Request, admit func() error) ([]byte, string, error) {
		req.URL.Scheme, req.URL.Host = "http", address
		data, mime, err := generation.DoBinaryWithDispatchAdmission(req, admit)
		var notSent generation.RequestNotSentError
		observed = errors.As(err, &notSent)
		transportErr = err
		return data, mime, err
	}, func(context.Context, time.Duration) error { return context.Canceled })
	if !observed {
		t.Fatal("the fake transport did not establish a no-connection result")
	}
	return transportErr
}

func finishNotSentAndReconcile(t *testing.T, f *teamImageRecoveryFixture) model.TeamGenerationCharge {
	t.Helper()
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "stage": taskruntime.StageRequestNotSent, "lease_owner": "", "lease_expires_at": nil}).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
		t.Fatal(err)
	}
	return charge
}

func TestTeamImageDefinitelyNotSentAutomaticallyRefunds(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	upload := model.ApiCallLog{ID: "prior-upload", UserID: f.task.UserID, TaskID: f.task.ID, RequestKind: "create", Method: "POST", Path: "/v1/media/uploads", Status: model.ApiCallStatusSucceeded, StatusCode: 200, StartedAt: time.Now()}
	if err := f.db.Create(&upload).Error; err != nil {
		t.Fatal(err)
	}
	upload.ID, upload.Path = "prior-upload-completion", "/v1/media/uploads/complete"
	if err := f.db.Create(&upload).Error; err != nil {
		t.Fatal(err)
	}
	sendWithoutConnection(t, f)
	noConnectionLog := model.ApiCallLog{ID: "no-connection", UserID: f.task.UserID, TaskID: f.task.ID, RequestKind: "create", Method: "POST", ErrorCode: "request_not_sent", Status: model.ApiCallStatusFailed, StartedAt: time.Now()}
	if err := f.db.Create(&noConnectionLog).Error; err != nil {
		t.Fatal(err)
	}
	charge := finishNotSentAndReconcile(t, f)
	if charge.Status != "refunded" {
		t.Fatalf("proven no-connection send was not automatically refunded: %s", charge.Status)
	}
}

func TestTeamImageNoConnectionTerminalFailureAutomaticallyRefunds(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	cause := sendWithoutConnection(t, f)
	if err := f.service.terminalCoordinator().HandleExecutionFailure(&f.task, cause, false, false); err == nil {
		t.Fatal("terminal failure did not retain the transport error")
	}
	if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
		t.Fatal(err)
	}
	var charge model.TeamGenerationCharge
	if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil || charge.Status != "refunded" {
		t.Fatalf("terminal no-connection failure did not reconcile: status=%s err=%v", charge.Status, err)
	}
}

func TestTeamImagePriorRunDoesNotBlockProvenUnsentRefund(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(f.row).Updates(map[string]any{"send_count": 1, "team_send_state": "uncertain"}).Error; err != nil {
		t.Fatal(err)
	}
	f.task.RouteRun, f.charge.RouteRun = 1, 1
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("route_run", 1).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&f.charge).Update("route_run", 1).Error; err != nil {
		t.Fatal(err)
	}
	f.freezeValidated(t)
	sendWithoutConnection(t, f)
	charge := finishNotSentAndReconcile(t, f)
	if charge.Status != "refunded" {
		t.Fatalf("an older run blocked the proven-unsent current run: %s", charge.Status)
	}
}

func TestTeamImagePriorUncertainSendPreventsNotSentRefund(t *testing.T) {
	for _, evidence := range []string{"unknown_attempt", "unknown_same_attempt", "prior_marked_uncertain", "accepted_receipt", "receipt_without_time", "unbound_old_receipt", "unknown_path_receipt"} {
		t.Run(evidence, func(t *testing.T) {
			f := newTeamImageRecoveryFixture(t)
			previous := f.row.AttemptID
			if evidence == "accepted_receipt" || evidence == "receipt_without_time" || evidence == "unbound_old_receipt" || evidence == "unknown_path_receipt" || evidence == "unknown_same_attempt" || evidence == "prior_marked_uncertain" {
				if err := f.db.Model(&model.RouteAttempt{}).Where("id = ?", previous).Update("dispatch_state", "not_sent").Error; err != nil {
					t.Fatal(err)
				}
			}
			if evidence == "accepted_receipt" || evidence == "receipt_without_time" || evidence == "unbound_old_receipt" || evidence == "unknown_path_receipt" {
				receipt := model.ApiCallLog{ID: "prior-receipt", UserID: f.task.UserID, TaskID: f.task.ID, RequestKind: "create", Method: "POST", Status: model.ApiCallStatusSucceeded, StatusCode: 200, StartedAt: time.Now()}
				if evidence == "receipt_without_time" {
					receipt.StartedAt = time.Time{}
				}
				if evidence == "unbound_old_receipt" {
					receipt.StartedAt = time.Now().Add(-time.Hour)
				}
				if evidence == "unknown_path_receipt" {
					receipt.Path = "/v1/unknown-operation"
				}
				if err := f.db.Create(&receipt).Error; err != nil {
					t.Fatal(err)
				}
			} else if evidence == "unknown_attempt" {
				if err := f.db.Model(f.row).Update("send_count", 1).Error; err != nil {
					t.Fatal(err)
				}
			} else if evidence == "prior_marked_uncertain" {
				if err := f.db.Model(f.row).Updates(map[string]any{"send_count": 1, "team_send_state": "uncertain"}).Error; err != nil {
					t.Fatal(err)
				}
			}
			f.freezeValidated(t)
			if evidence == "unknown_same_attempt" {
				_, _, _ = f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(_ *http.Request, admit func() error) ([]byte, string, error) {
					if err := admit(); err != nil {
						return nil, "", err
					}
					return nil, "", io.ErrUnexpectedEOF
				}, func(context.Context, time.Duration) error { return context.Canceled })
			}
			sendWithoutConnection(t, f)
			var latest model.ImageSubmission
			if err := f.db.First(&latest, "attempt_id = ?", f.row.AttemptID).Error; err != nil || latest.TeamSendState != "uncertain" {
				t.Fatalf("prior %s was not retained after the later no-connection send: state=%s err=%v", evidence, latest.TeamSendState, err)
			}
			charge := finishNotSentAndReconcile(t, f)
			if charge.Status != "reserved" || !errors.Is(f.refund(), team.ErrGenerationReview) {
				t.Fatalf("later no-connection result erased previous %s: %s", evidence, charge.Status)
			}
		})
	}
}

func (f *teamImageRecoveryFixture) freezeValidated(t *testing.T) {
	t.Helper()
	attempt := &model.RouteAttempt{ID: "validated-attempt", TaskID: f.task.ID, RouteRun: f.task.RouteRun, AttemptNumber: 2, ChannelID: "original-image-channel", Status: "dispatching", DispatchState: "submission_unknown", StartedAt: time.Now()}
	if err := f.db.Create(attempt).Error; err != nil {
		t.Fatal(err)
	}
	ctx := withProviderSubmissionKey(withProviderAnalytics(context.Background(), f.service, f.task), attempt)
	ctx = generation.WithImageReplayProtocol(ctx, generation.ImageReplayProtocol)
	ctx = context.WithValue(ctx, imageTaskContext{}, f.task)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, f.server.URL+"/v1/images/generations", bytes.NewReader(f.body))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("Authorization", "Bearer private-test-key")
	f.row, _, err = prepareImageSubmission(f.service, req)
	if err != nil {
		t.Fatal(err)
	}
	wire, err := f.service.imageSubmissionWire(f.row)
	if err != nil || wire.TeamChargeFingerprint == "" {
		t.Fatalf("validated frozen request has no witness: %v", err)
	}
	f.key = wire.Header.Get("Idempotency-Key")
}

func TestTeamImageValidatedRecoveryKeepsOriginalRequest(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	f.freezeValidated(t)
	send := func(req *http.Request, admit func() error) ([]byte, string, error) {
		if req.GetBody == nil {
			t.Error("declared replay protocol lost its rewindable request body")
		}
		return f.send(req, admit)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("input_json", `{"mode":"image","prompt":"changed later"}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, send, noImageWait); err != nil {
		t.Fatalf("reserved recovery failed: %v", err)
	}
	if err := f.db.Model(&f.charge).Update("status", "settled").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, send, noImageWait); err != nil {
		t.Fatalf("settled recovery failed: %v", err)
	}
	if f.hits.Load() != 2 {
		t.Fatalf("original request was not replayed: hits=%d", f.hits.Load())
	}
}

func TestTeamImageValidatedRecoveryRejectsChangedCharge(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	f.freezeValidated(t)
	if err := f.db.Model(&f.charge).Update("quality", "high").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, f.send, noImageWait); err == nil || f.hits.Load() != 0 {
		t.Fatalf("changed charge was sent: err=%v hits=%d", err, f.hits.Load())
	}
}

func TestTeamImageUnverifiedRecoveryRejectsChangedInput(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("input_json", `{"mode":"image","prompt":"changed later","config":{"model":"gpt-image-2","interfaceType":"openai-image"}}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, f.send, noImageWait); err == nil || f.hits.Load() != 0 {
		t.Fatalf("unverified changed input was sent: err=%v hits=%d", err, f.hits.Load())
	}
}

func TestTeamWorkflowFrozenImageTimeoutDoesNotResend(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}); err != nil {
		t.Fatal(err)
	}
	f.charge.OperationID = "team-workflow-chain:fixture"
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Update("operation_id", f.charge.OperationID).Error; err != nil {
		t.Fatal(err)
	}
	run := model.TeamCanvasWorkflowRun{ID: "workflow-run", TeamID: f.task.UserID, MemberID: f.charge.MemberID, CanvasID: f.charge.CanvasID, StepOperationID: f.charge.OperationID}
	step := model.TeamCanvasWorkflowRunStep{ID: "workflow-step", TeamID: f.task.UserID, RunID: run.ID, NodeID: "first", CanvasNodeID: f.charge.NodeID, StepOperationID: f.charge.OperationID, Status: "running"}
	if err := f.db.Create(&run).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Create(&step).Error; err != nil {
		t.Fatal(err)
	}
	calls := 0
	_, _, err := f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(_ *http.Request, admit func() error) ([]byte, string, error) {
		if err := admit(); err != nil {
			return nil, "", err
		}
		calls++
		return nil, "", context.DeadlineExceeded
	}, noImageWait)
	if err == nil || calls != 1 || f.row.SendCount != 1 {
		t.Fatalf("timeout triggered another send: calls=%d sends=%d err=%v", calls, f.row.SendCount, err)
	}
	task := f.failed(t)
	for i := 0; i < 2; i++ {
		_, _, _ = f.service.failedImageResultWith(context.Background(), task, f.send)
	}
	if f.hits.Load() != 0 || !errors.Is(f.refund(), team.ErrGenerationReview) {
		t.Fatalf("unknown original request was replayed or refunded: hits=%d", f.hits.Load())
	}
}

func TestTeamWorkflowFrozenImageRechecksReferenceAtDispatch(t *testing.T) {
	f := newTeamImageRecoveryFixture(t)
	if err := f.db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}); err != nil {
		t.Fatal(err)
	}
	picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
	if err != nil {
		t.Fatal(err)
	}
	resource, err := f.service.ResourceService().UploadLocalFile(f.task.UserID, "fixture.png", int64(len(picture)), "image", 1, 1, 0, bytes.NewReader(picture))
	if err != nil {
		t.Fatal(err)
	}
	fingerprint, err := generation.TeamWorkflowResourceFingerprint(*resource, sha256.Sum256(picture))
	if err != nil {
		t.Fatal(err)
	}
	f.charge.OperationID = "team-workflow-chain:dispatch"
	f.charge.ImageReferenceSnapshot = model.TeamImageReferenceSnapshot([]string{"resource:" + resource.ID})
	if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", f.charge.ID).Updates(map[string]any{"operation_id": f.charge.OperationID, "image_reference_key": f.charge.ImageReferenceSnapshot}).Error; err != nil {
		t.Fatal(err)
	}
	f.task.InputJSON = `{"mode":"image","prompt":"a boat","config":{"model":"gpt-image-2","interfaceType":"openai-image","size":"1024x1024","quality":"standard","count":"1"},"referenceImages":[{"storageKey":"resource:` + resource.ID + `"}]}`
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Update("input_json", f.task.InputJSON).Error; err != nil {
		t.Fatal(err)
	}
	run := model.TeamCanvasWorkflowRun{ID: "workflow-run", TeamID: f.task.UserID, MemberID: f.charge.MemberID, CanvasID: f.charge.CanvasID, StepOperationID: f.charge.OperationID}
	steps := []model.TeamCanvasWorkflowRunStep{
		{ID: "previous-step", TeamID: f.task.UserID, RunID: run.ID, Sequence: 0, NodeID: "previous", CanvasNodeID: "previous-node", StepOperationID: "previous-operation", Status: "succeeded", ResourceID: resource.ID, ResourceFingerprint: fingerprint},
		{ID: "current-step", TeamID: f.task.UserID, RunID: run.ID, Sequence: 1, NodeID: "current", CanvasNodeID: f.charge.NodeID, PreviousCanvasNodeID: "previous-node", StepOperationID: f.charge.OperationID, Status: "running", ReferenceResourceID: resource.ID, ReferenceFingerprint: fingerprint, NodeJSON: `{}`},
	}
	if err := f.db.Create(&run).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Create(&steps).Error; err != nil {
		t.Fatal(err)
	}
	var body bytes.Buffer
	writer := multipart.NewWriter(&body)
	for name, value := range map[string]string{"model": "gpt-image-2", "prompt": "a boat", "n": "1", "size": "1024x1024", "quality": "standard"} {
		if err := writer.WriteField(name, value); err != nil {
			t.Fatal(err)
		}
	}
	part, err := writer.CreatePart(textproto.MIMEHeader{"Content-Disposition": {`form-data; name="image"; filename="fixture.png"`}, "Content-Type": {"image/png"}})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := part.Write(picture); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	wire, err := f.service.imageSubmissionWire(f.row)
	if err != nil {
		t.Fatal(err)
	}
	wire.URL = f.server.URL + "/v1/images/edits"
	wire.Header.Set("Content-Type", writer.FormDataContentType())
	wire.Body = body.Bytes()
	encoded, err := json.Marshal(wire)
	if err != nil {
		t.Fatal(err)
	}
	f.row.RequestCipher, err = f.service.encryptSettingSecret(string(encoded))
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Save(f.row).Error; err != nil {
		t.Fatal(err)
	}
	if f.row.SendCount != 0 || f.row.ResponseAccepted || f.row.TeamSendState == model.TeamSendUncertain {
		t.Fatalf("fixture has prior submission: sends=%d accepted=%t state=%q", f.row.SendCount, f.row.ResponseAccepted, f.row.TeamSendState)
	}
	if err := generation.NewTeamPricingGuard(f.service.repo).CheckTeamWorkflowUnsent(context.Background(), &f.charge); err != nil {
		t.Fatalf("expected an unsent workflow fixture: %v", err)
	}
	attempted, queued := false, false
	_, _, err = f.service.sendImageSubmissionWith(context.Background(), f.task, f.row, func(_ *http.Request, admit func() error) ([]byte, string, error) {
		queued = true
		if err := f.db.Model(&model.Resource{}).Where("id = ?", resource.ID).Update("e_tag", "changed-in-queue").Error; err != nil {
			t.Fatal(err)
		}
		if err := admit(); err != nil {
			return nil, "", err
		}
		attempted = true
		return nil, "", errors.New("unexpected send")
	}, noImageWait)
	if err == nil || !queued || attempted || f.row.SendCount != 0 {
		var causes []string
		for cause := err; cause != nil; cause = errors.Unwrap(cause) {
			causes = append(causes, cause.Error())
		}
		t.Fatalf("queued version change crossed dispatch: queued=%t attempted=%t sends=%d errors=%q", queued, attempted, f.row.SendCount, causes)
	}
}

func TestTeamWorkflowManagedMissingTaskDoesNotResubmit(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	var posts, queries atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method == http.MethodGet {
			queries.Add(1)
			managedNotFound(w)
			return
		}
		posts.Add(1)
		w.WriteHeader(http.StatusAccepted)
	}))
	t.Cleanup(server.Close)
	svc, db, task, _ := managedMissingImageFixture(t, server.URL)
	if err := db.AutoMigrate(&model.TeamCanvasWorkflowRun{}, &model.TeamCanvasWorkflowRunStep{}); err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "workflow-charge", TeamID: task.UserID, MemberID: "member", OperationID: "team-workflow-chain:managed", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: task.RouteRun, Status: "reserved", Kind: "image", ModelKey: "beeftv::fixture", Points: 8}
	run := model.TeamCanvasWorkflowRun{ID: "managed-workflow", TeamID: task.UserID, MemberID: charge.MemberID, CanvasID: charge.CanvasID, StepOperationID: charge.OperationID}
	step := model.TeamCanvasWorkflowRunStep{ID: "managed-step", TeamID: task.UserID, RunID: run.ID, NodeID: "first", CanvasNodeID: charge.NodeID, StepOperationID: charge.OperationID, Status: "running"}
	for _, value := range []any{&model.Team{ID: task.UserID, WorkspaceID: "owner", Name: "team"}, &model.TeamPointAccount{TeamID: task.UserID}, &charge, &run, &step} {
		if err := db.Create(value).Error; err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Model(&model.ImageSubmission{}).Where("task_id = ? AND user_id = ?", task.ID, task.UserID).Update("team_send_state", model.TeamSendUncertain).Error; err != nil {
		t.Fatal(err)
	}
	ctx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: server.URL})
	for i := 0; i < 2; i++ {
		_, _ = svc.RecoverTask(localtask.WithManualRecovery(ctx), task.UserID, task.ID)
	}
	if queries.Load() == 0 || posts.Load() != 0 {
		t.Fatalf("managed recovery did not only query: queries=%d posts=%d", queries.Load(), posts.Load())
	}
	var current model.TeamGenerationCharge
	if err := db.First(&current, "id = ?", charge.ID).Error; err != nil || current.Status != "reserved" {
		t.Fatalf("unknown managed charge was changed: %+v %v", current, err)
	}
	if _, err := team.New(db).ResolveGeneration(task.UserID, charge.ID, team.Principal{WorkspaceID: "owner"}, "refunded", "fixture review"); !errors.Is(err, team.ErrGenerationReview) {
		t.Fatalf("unknown managed submission was refunded: %v", err)
	}
}

func TestPersonalImageUnsentRecoveryKeepsExistingBehavior(t *testing.T) {
	s, db, task, row, _ := imageSubmissionFixture(t, false)
	if err := db.Model(&model.ModelChannel{}).Where("id = ?", "channel").Update("enabled", false).Error; err != nil {
		t.Fatal(err)
	}
	var sends int
	_, _, err := s.sendImageSubmissionWith(context.Background(), task, row, func(_ *http.Request, admit func() error) ([]byte, string, error) {
		if err := admit(); err != nil {
			return nil, "", err
		}
		sends++
		return []byte(`{"data":[{"b64_json":"YQ=="}]}`), "application/json", nil
	}, noImageWait)
	if err != nil || sends != 1 {
		t.Fatalf("personal recovery changed: sends=%d err=%v", sends, err)
	}
}

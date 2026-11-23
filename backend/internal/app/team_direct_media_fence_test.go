package app

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
	"net"
	"net/http"
	"net/http/httptest"
	"net/http/httptrace"
	"net/textproto"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/platform"
	"infinite-canvas/backend/internal/team"
)

type directMediaFenceFixture struct {
	*teamImageRecoveryFixture
	attempt     *model.RouteAttempt
	path        string
	contentType string
	body        []byte
}

func newDirectMediaFenceFixture(t *testing.T, kind, prior string) *directMediaFenceFixture {
	t.Helper()
	f := &directMediaFenceFixture{teamImageRecoveryFixture: newTeamImageRecoveryFixture(t), contentType: "application/json"}
	f.service.coordinator = platform.NewLocalCoordinator()
	if err := f.db.Model(&model.RouteAttempt{}).Where("id = ?", f.row.AttemptID).Update("dispatch_state", "not_sent").Error; err != nil {
		t.Fatal(err)
	}
	if prior == "unknown" {
		if err := f.db.Model(f.row).Updates(map[string]any{"send_count": 1, "team_send_state": model.TeamSendUncertain}).Error; err != nil {
			t.Fatal(err)
		}
	}
	input := generation.Input{Prompt: "hello", Config: generation.Config{Model: "fixture-model", ChannelID: "original-image-channel"}}
	f.charge.ModelKey = "original-image-channel::fixture-model"
	switch kind {
	case "generate", "edit":
		input.Mode, input.Config.InterfaceType = "image", "openai-image"
		input.Config.Size, input.Config.Quality, input.Config.Count = "1024x1024", "standard", "1"
		f.task.Type, f.charge.Kind = "canvas_image", "image"
		f.path = "/v1/images/generations"
		f.body = []byte(`{"model":"fixture-model","prompt":"hello","n":1,"size":"1024x1024","quality":"standard"}`)
		if kind == "edit" {
			picture, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII=")
			if err != nil {
				t.Fatal(err)
			}
			resource, err := f.service.ResourceService().UploadLocalFile(f.task.UserID, "source.png", int64(len(picture)), "image", 1, 1, 0, bytes.NewReader(picture))
			if err != nil {
				t.Fatal(err)
			}
			key := "resource:" + resource.ID
			input.ReferenceImages = []generation.Media{{StorageKey: key}}
			f.charge.ImageReferenceSnapshot = model.TeamImageReferenceSnapshot([]string{key})
			var raw bytes.Buffer
			writer := multipart.NewWriter(&raw)
			for key, value := range map[string]string{"model": "fixture-model", "prompt": "hello", "n": "1", "size": "1024x1024", "quality": "standard"} {
				if err := writer.WriteField(key, value); err != nil {
					t.Fatal(err)
				}
			}
			header := make(textproto.MIMEHeader)
			header.Set("Content-Disposition", `form-data; name="image"; filename="source.png"`)
			header.Set("Content-Type", "image/png")
			part, err := writer.CreatePart(header)
			if err != nil {
				t.Fatal(err)
			}
			if _, err := part.Write(picture); err != nil {
				t.Fatal(err)
			}
			if err := writer.Close(); err != nil {
				t.Fatal(err)
			}
			f.path, f.contentType, f.body = "/v1/images/edits", writer.FormDataContentType(), raw.Bytes()
		}
	case "audio":
		input.Mode, input.Config.InterfaceType = "audio", "openai-audio"
		input.Config.AudioVoice, input.Config.AudioFormat, input.Config.AudioSpeed = "alloy", "wav", "1"
		f.task.Type, f.charge.Kind = "canvas_audio", "audio"
		f.charge.AudioVoice, f.charge.AudioFormat, f.charge.TextCharacters = "alloy", "wav", 5
		f.path = "/v1/audio/speech"
		f.body = []byte(`{"model":"fixture-model","input":"hello","voice":"alloy","response_format":"wav","speed":1}`)
	case "video":
		input.Mode, input.Config.InterfaceType = "video", "newapi-channel-2"
		input.Config.Size, input.Config.VideoSeconds, input.Config.VQuality = "16:9", "1", "720p"
		f.task.Type, f.charge.Kind = "canvas_video", "video"
		f.charge.Resolution, f.charge.AspectRatio, f.charge.DurationMs = "720p", "16:9", 1000
		f.path = "/v1/video/generations"
		f.body = []byte(`{"model":"fixture-model","prompt":"hello","seconds":"1","resolution":"720p","aspect_ratio":"16:9","generate_audio":false}`)
	default:
		t.Fatal("unknown fixture kind")
	}
	encoded, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	f.task.InputJSON = string(encoded)
	if err := f.db.Save(&f.task).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.db.Save(&f.charge).Error; err != nil {
		t.Fatal(err)
	}
	f.attempt = &model.RouteAttempt{ID: "single-attempt", TaskID: f.task.ID, RouteRun: f.task.RouteRun, AttemptNumber: 2, ChannelID: "original-image-channel", Status: "dispatching", DispatchState: "submission_unknown", StartedAt: time.Now()}
	if err := f.db.Create(f.attempt).Error; err != nil {
		t.Fatal(err)
	}
	if prior == "accepted" {
		receipt := model.ApiCallLog{ID: "previous-receipt", UserID: f.task.UserID, TaskID: f.task.ID, RequestKind: "create", Method: "POST", Path: f.path, Status: model.ApiCallStatusSucceeded, StatusCode: 200, StartedAt: time.Now()}
		if err := f.db.Create(&receipt).Error; err != nil {
			t.Fatal(err)
		}
	}
	return f
}

func (f *directMediaFenceFixture) request(t *testing.T, origin string) *http.Request {
	t.Helper()
	ctx := withProviderSubmissionKey(withProviderAnalytics(context.Background(), f.service, f.task), f.attempt)
	ctx = generation.WithRequestKind(ctx, "create")
	ctx = context.WithValue(ctx, imageTaskContext{}, f.task)
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, origin+f.path, bytes.NewReader(f.body))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Content-Type", f.contentType)
	req.Header.Set("Authorization", "Bearer fixture")
	return req
}

func TestTeamDirectMediaNoConnectionAndPriorEvidence(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		for _, prior := range []string{"none", "unknown", "accepted"} {
			t.Run(kind+"/"+prior, func(t *testing.T) {
				f := newDirectMediaFenceFixture(t, kind, prior)
				listener, err := net.Listen("tcp", "127.0.0.1:0")
				if err != nil {
					t.Fatal(err)
				}
				address := listener.Addr().String()
				if err := listener.Close(); err != nil {
					t.Fatal(err)
				}
				_, _, sendErr := generation.DoBinary(f.request(t, "http://"+address))
				if prior == "none" {
					var notSent generation.RequestNotSentError
					if !errors.As(sendErr, &notSent) {
						t.Fatalf("expected no-connection evidence, got %v", sendErr)
					}
				} else {
					var unknown generation.SubmissionUnknownError
					if !errors.As(sendErr, &unknown) {
						t.Fatalf("prior uncertain send must block dispatch, got %v", sendErr)
					}
				}
				row, err := f.service.repo.ImageSubmission(f.attempt.ID, f.task.ID, f.task.UserID)
				if err != nil || row.SendCount != 1 || row.RequestCipher != "" {
					t.Fatalf("single-send record: count=%d cipher=%t err=%v", row.SendCount, row.RequestCipher != "", err)
				}
				wantState := model.TeamSendNotSent
				if prior != "none" {
					wantState = model.TeamSendUncertain
				}
				if row.TeamSendState != wantState {
					t.Fatalf("send state=%s, want %s", row.TeamSendState, wantState)
				}
				_ = f.service.terminalCoordinator().HandleExecutionFailure(&f.task, sendErr, false, false)
				if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
					t.Fatal(err)
				}
				var charge model.TeamGenerationCharge
				if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
					t.Fatal(err)
				}
				if prior == "none" && charge.Status != "refunded" {
					t.Fatalf("proven unsent charge stayed %s", charge.Status)
				}
				if prior != "none" && (charge.Status != "reserved" || !errors.Is(f.refund(), team.ErrGenerationReview)) {
					t.Fatalf("previous %s was erased: charge=%s", prior, charge.Status)
				}
			})
		}
	}
}

func TestTeamDirectMediaPriorUncertainDoesNotPost(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		for _, prior := range []string{"unknown", "accepted"} {
			t.Run(kind+"/"+prior, func(t *testing.T) {
				f := newDirectMediaFenceFixture(t, kind, prior)
				var posts atomic.Int32
				server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
					posts.Add(1)
					w.WriteHeader(http.StatusOK)
				}))
				t.Cleanup(server.Close)
				_, _, err := generation.DoBinary(f.request(t, server.URL))
				var unknown generation.SubmissionUnknownError
				if !errors.As(err, &unknown) || posts.Load() != 0 {
					t.Fatalf("previous %s: err=%v posts=%d", prior, err, posts.Load())
				}
				if !errors.Is(f.refund(), team.ErrGenerationReview) {
					t.Fatal("unresolved original send must retain its reservation")
				}
			})
		}
	}
}

func TestTeamDirectMediaNeverReplaysSingleSend(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			f := newDirectMediaFenceFixture(t, kind, "none")
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodPost && r.URL.Path == f.path {
					posts.Add(1)
					_, _ = io.Copy(io.Discard, r.Body)
					w.WriteHeader(http.StatusServiceUnavailable)
					return
				}
				http.NotFound(w, r)
			}))
			t.Cleanup(server.Close)
			_, _, _ = generation.DoBinary(f.request(t, server.URL))
			_, _, _ = generation.DoBinary(f.request(t, server.URL))
			if kind == "generate" || kind == "edit" {
				_, handled, err := f.service.recoverImageSubmission(f.request(t, server.URL).Context(), f.task)
				if !handled || err == nil {
					t.Fatalf("non-replayable image entered recovery: handled=%t err=%v", handled, err)
				}
			}
			if posts.Load() != 1 {
				t.Fatalf("non-replayable request was posted %d times", posts.Load())
			}
			if kind == "video" {
				_, managed, err := f.service.managedTaskRecoveryQuery(context.Background(), f.task)
				if err != nil || managed {
					t.Fatalf("single-send record changed direct video recovery: managed=%t err=%v", managed, err)
				}
			}
		})
	}
}

func TestTeamDirectMediaDoesNotTransportReplay(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			f := newDirectMediaFenceFixture(t, kind, "none")
			var posts, reused atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodGet && r.URL.Path == "/warm" {
					_, _ = w.Write([]byte("warm"))
					return
				}
				if r.Method != http.MethodPost || r.URL.Path != f.path {
					http.NotFound(w, r)
					return
				}
				_, _ = io.Copy(io.Discard, r.Body)
				if posts.Add(1) == 1 {
					conn, _, err := w.(http.Hijacker).Hijack()
					if err != nil {
						t.Error(err)
						return
					}
					_ = conn.Close()
					return
				}
				_, _ = w.Write([]byte(`{"id":"duplicate"}`))
			}))
			t.Cleanup(server.Close)
			warm, err := http.NewRequest(http.MethodGet, server.URL+"/warm", nil)
			if err != nil {
				t.Fatal(err)
			}
			if _, _, err := generation.DoBinary(warm); err != nil {
				t.Fatal(err)
			}
			req := f.request(t, server.URL)
			if req.GetBody == nil || req.ContentLength <= 0 {
				t.Fatal("fixture must initially contain a rewindable nonempty body")
			}
			header := "Idempotency-Key"
			if kind == "edit" || kind == "video" {
				header = "X-Idempotency-Key"
			}
			req.Header.Set(header, "channel-fixture")
			req = req.WithContext(httptrace.WithClientTrace(req.Context(), &httptrace.ClientTrace{GotConn: func(info httptrace.GotConnInfo) {
				if info.Reused {
					reused.Add(1)
				}
			}}))
			_, _, err = generation.DoBinary(req)
			if err == nil || posts.Load() != 1 || reused.Load() == 0 {
				t.Fatalf("transport replay: posts=%d reused=%d err=%v", posts.Load(), reused.Load(), err)
			}
		})
	}
}

func TestTeamDirectMediaRefundedDoesNotPost(t *testing.T) {
	for _, kind := range []string{"generate", "edit", "audio", "video"} {
		t.Run(kind, func(t *testing.T) {
			f := newDirectMediaFenceFixture(t, kind, "none")
			if err := f.db.Model(&f.charge).Update("status", "refunded").Error; err != nil {
				t.Fatal(err)
			}
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodPost {
					posts.Add(1)
				}
				w.WriteHeader(http.StatusOK)
			}))
			t.Cleanup(server.Close)
			_, _, err := generation.DoBinary(f.request(t, server.URL))
			if err == nil || posts.Load() != 0 {
				t.Fatalf("refunded request: err=%v posts=%d", err, posts.Load())
			}
		})
	}
}

func TestPersonalDirectMediaDoesNotRegisterTeamSend(t *testing.T) {
	for _, tc := range []struct{ kind, taskType, path string }{
		{"generate", "canvas_image", "/v1/images/generations"},
		{"edit", "canvas_image", "/v1/images/edits"},
		{"audio", "canvas_audio", "/v1/audio/speech"},
		{"video", "canvas_video", "/v1/video/generations"},
	} {
		t.Run(tc.kind, func(t *testing.T) {
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			s, db, task, _, _ := imageSubmissionFixture(t, false)
			s.coordinator = platform.NewLocalCoordinator()
			task.Type = tc.taskType
			attempt := &model.RouteAttempt{ID: "personal-direct-attempt", TaskID: task.ID, RouteRun: task.RouteRun, AttemptNumber: 2, ChannelID: "channel", StartedAt: time.Now()}
			if err := db.Create(attempt).Error; err != nil {
				t.Fatal(err)
			}
			body := []byte("personal fixture body")
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				got, _ := io.ReadAll(r.Body)
				if r.Method != http.MethodPost || r.URL.Path != tc.path || !bytes.Equal(got, body) {
					t.Error("personal request changed")
				}
				posts.Add(1)
				_, _ = w.Write([]byte("fixture response"))
			}))
			t.Cleanup(server.Close)
			ctx := withProviderSubmissionKey(withProviderAnalytics(context.Background(), s, task), attempt)
			ctx = context.WithValue(ctx, imageTaskContext{}, task)
			req, err := http.NewRequestWithContext(ctx, http.MethodPost, server.URL+tc.path, bytes.NewReader(body))
			if err != nil {
				t.Fatal(err)
			}
			got, _, err := generation.DoBinary(req)
			if err != nil || string(got) != "fixture response" || posts.Load() != 1 || req.GetBody == nil {
				t.Fatalf("personal send: response=%q posts=%d err=%v", got, posts.Load(), err)
			}
			var count int64
			if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", attempt.ID).Count(&count).Error; err != nil || count != 0 {
				t.Fatalf("personal send acquired team record: count=%d err=%v", count, err)
			}
		})
	}
}

func TestTeamDirectVideoReceiptAllowsOriginalReadAfterRefund(t *testing.T) {
	f := newDirectMediaFenceFixture(t, "video", "none")
	var posts, gets atomic.Int32
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == f.path:
			posts.Add(1)
			_, _ = w.Write([]byte(`{"id":"original"}`))
		case r.Method == http.MethodGet && r.URL.Path == f.path+"/original":
			gets.Add(1)
			_, _ = w.Write([]byte(`{"code":"success","data":{"task_id":"original","status":"IN_PROGRESS"}}`))
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(server.Close)
	if _, _, err := generation.DoBinary(f.request(t, server.URL)); err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&f.charge).Update("status", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	f.service.pluginRuntime = pluginRuntimeFromRecords(nil)
	if err := f.service.pluginRuntime.registrySnapshot().Register(recoveryTestAdapter(t)); err != nil {
		t.Fatal(err)
	}
	input, err := json.Marshal(generation.Input{Mode: "video", Config: generation.Config{BaseURL: server.URL, APIKey: "fixture", Model: "fixture-model", InterfaceType: "newapi-channel-2"}})
	if err != nil {
		t.Fatal(err)
	}
	if err := f.db.Model(&model.Task{}).Where("id = ?", f.task.ID).Updates(map[string]any{"status": model.TaskStatusFailed, "lease_owner": "", "lease_expires_at": nil, "provider_request_id": "original", "input_json": string(input)}).Error; err != nil {
		t.Fatal(err)
	}
	result, err := f.service.QueryFailedVideoTask(context.Background(), f.task.UserID, f.task.ID)
	if err != nil || result == nil || result.Recovered || result.Task.ProviderRequestID != "original" || posts.Load() != 1 || gets.Load() != 1 {
		t.Fatalf("original task query: result=%+v posts=%d gets=%d err=%v", result, posts.Load(), gets.Load(), err)
	}
}

func TestTeamDirectMediaUnbilled4xxAutoRefundsWithoutReplay(t *testing.T) {
	cases := []struct {
		name         string
		prior        string
		status       int
		body         string
		wantPosts    int32
		wantBilling  string
		wantCharge   string
		wantBalance  int64
		wantRetryErr bool
	}{
		{
			name:        "http400_invalid_resolution",
			prior:       "none",
			status:      http.StatusBadRequest,
			body:        `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"invalid_resolution\",\"message\":\"resolution is not supported by the configured model\",\"data\":null}"}`,
			wantPosts:   1,
			wantBilling: "refunded",
			wantCharge:  "refunded",
			wantBalance: 8,
		},
		{
			name:        "http403_insufficient_user_quota",
			prior:       "none",
			status:      http.StatusForbidden,
			body:        `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"insufficient_user_quota\",\"message\":\"预扣费额度失败, 用户剩余额度: ＄6.340000, 需要预扣费额度: ＄6.900000\",\"data\":null}"}`,
			wantPosts:   1,
			wantBilling: "refunded",
			wantCharge:  "refunded",
			wantBalance: 8,
		},
		{
			name:        "http503_service_unavailable",
			prior:       "none",
			status:      http.StatusServiceUnavailable,
			body:        `{"error":{"code":"unavailable","message":"temporary upstream failure"}}`,
			wantPosts:   1,
			wantBilling: "",
			wantCharge:  "reserved",
			wantBalance: 0,
		},
		{
			name:        "prior_unknown_never_sends_or_refunds",
			prior:       "unknown",
			status:      http.StatusBadRequest,
			body:        `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"invalid_resolution\",\"message\":\"resolution is not supported by the configured model\",\"data\":null}"}`,
			wantPosts:   0,
			wantBilling: "",
			wantCharge:  "reserved",
			wantBalance: 0,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			f := newDirectMediaFenceFixture(t, "video", tc.prior)
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Method == http.MethodPost && r.URL.Path == f.path {
					posts.Add(1)
					_, _ = io.Copy(io.Discard, r.Body)
					w.Header().Set("Content-Type", "application/json")
					w.WriteHeader(tc.status)
					_, _ = w.Write([]byte(tc.body))
					return
				}
				http.NotFound(w, r)
			}))
			t.Cleanup(server.Close)

			_, _, sendErr := generation.DoBinary(f.request(t, server.URL))
			if sendErr == nil {
				t.Fatal("expected HTTP/fence error")
			}
			// Second attempt must still be blocked by the single-send fence even for auto-refunded 4xx.
			_, _, secondErr := generation.DoBinary(f.request(t, server.URL))
			if secondErr == nil {
				t.Fatal("second attempt must be fenced")
			}
			if posts.Load() != tc.wantPosts {
				t.Fatalf("posts = %d, want %d", posts.Load(), tc.wantPosts)
			}
			row, err := f.service.repo.ImageSubmission(f.attempt.ID, f.task.ID, f.task.UserID)
			if err != nil || row.TeamSendState != model.TeamSendUncertain {
				t.Fatalf("row = %+v (err=%v), want team_send_state=%s", row, err, model.TeamSendUncertain)
			}
			_ = f.service.terminalCoordinator().HandleExecutionFailure(&f.task, sendErr, false, false)
			var taskAfter model.Task
			if err := f.db.First(&taskAfter, "id = ?", f.task.ID).Error; err != nil {
				t.Fatal(err)
			}
			if taskAfter.ProviderBillingState() != tc.wantBilling {
				t.Fatalf("ProviderBillingState = %q, want %q", taskAfter.ProviderBillingState(), tc.wantBilling)
			}
			if _, err := f.team.ReconcileBatch(context.Background(), ""); err != nil {
				t.Fatal(err)
			}
			var charge model.TeamGenerationCharge
			var account model.TeamPointAccount
			if err := f.db.First(&charge, "id = ?", f.charge.ID).Error; err != nil {
				t.Fatal(err)
			}
			if err := f.db.First(&account, "team_id = ?", f.task.UserID).Error; err != nil {
				t.Fatal(err)
			}
			if charge.Status != tc.wantCharge || account.Balance != tc.wantBalance {
				t.Fatalf("charge.Status=%s account.Balance=%d, want charge=%s balance=%d", charge.Status, account.Balance, tc.wantCharge, tc.wantBalance)
			}
		})
	}
}

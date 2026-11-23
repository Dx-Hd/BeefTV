package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/localcrypto"
	"infinite-canvas/backend/internal/mediaattempt"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type characterVideoPorts struct{ *characterManagedPorts }

func (*characterVideoPorts) ResourceUploadBytes(context.Context) (int64, error) { return 64 << 20, nil }

func TestTeamCharacterVideoManagedTransportUsesFrozenPlan(t *testing.T) {
	for _, scenario := range []string{"ordinary-allowed", "ordinary-missing-validator", "ordinary-injected-frame", "ordinary-refunded", "ordinary-changed-after-upload", "allowed", "missing-validator", "member-revoked", "changed-bytes", "changed-task", "refunded", "wrong-order", "injected-frame", "capability-shrunk", "version-changed", "changed-after-upload", "revoked-after-upload", "refunded-after-upload", "task-changed-after-upload", "capability-after-upload"} {
		t.Run(scenario, func(t *testing.T) { testTeamCharacterVideoManagedTransport(t, scenario) })
	}
}

func testTeamCharacterVideoManagedTransport(t *testing.T, scenario string) {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	f := newCharacterVideoFixture(t)
	ordinary := strings.HasPrefix(scenario, "ordinary-")
	if ordinary {
		scenario = strings.TrimPrefix(scenario, "ordinary-")
		metadata := firstCharacterTarget(f.document, "target")["metadata"].(map[string]any)
		delete(metadata, "videoEditOperation")
		delete(metadata, "videoReferenceOrder")
		raw, err := json.Marshal(f.document)
		if err != nil {
			t.Fatal(err)
		}
		if err := f.db.Model(&model.CanvasProject{}).Where("id = ?", "canvas").Update("payload_json", string(raw)).Error; err != nil {
			t.Fatal(err)
		}
	}
	var mu sync.Mutex
	uploads := map[string]beeftv.UploadRequest{}
	objects := map[string][]byte{}
	var submitted beeftv.MediaRequest
	var tickets, posts int
	var frozen *model.TeamMediaCharacterContext
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		switch {
		case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"video"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
			var input beeftv.UploadRequest
			if err := json.NewDecoder(r.Body).Decode(&input); err != nil {
				t.Error(err)
			}
			mu.Lock()
			tickets++
			ticket := fmt.Sprintf("ticket-%d", tickets)
			uploads[ticket] = input
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: ticket, UploadURL: upstream.URL + "/put/" + ticket, UploadMethod: "PUT"})
		case r.Method == http.MethodPut && strings.HasPrefix(r.URL.Path, "/put/"):
			body, _ := io.ReadAll(r.Body)
			mu.Lock()
			objects[strings.TrimPrefix(r.URL.Path, "/put/")] = body
			mu.Unlock()
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
			var completion struct {
				Ticket string `json:"ticket"`
			}
			if err := json.NewDecoder(r.Body).Decode(&completion); err != nil {
				t.Error(err)
			}
			mu.Lock()
			input := uploads[completion.Ticket]
			last := frozen != nil && len(objects) == len(frozen.References)
			mu.Unlock()
			if last {
				switch scenario {
				case "changed-after-upload":
					changed := append([]byte(nil), f.bytes["a"]...)
					changed[len(changed)-1] ^= 1
					if _, err := f.local.ResourceService().WriteObject(f.media["a"], "", bytes.NewReader(changed)); err != nil {
						t.Error(err)
					}
				case "revoked-after-upload":
					if err := f.db.Model(&model.TeamMember{}).Where("id = ?", f.member.ID).Update("active", false).Error; err != nil {
						t.Error(err)
					}
				case "refunded-after-upload":
					if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", "charge").Update("status", "refunded").Error; err != nil {
						t.Error(err)
					}
				case "task-changed-after-upload":
					if err := f.db.Model(&model.Task{}).Where("id = ?", "task").Update("input_json", gorm.Expr("input_json || ' '")).Error; err != nil {
						t.Error(err)
					}
				case "capability-after-upload":
					f.profile.Video.References.MaxImages = 4
					f.updateProfile(t)
				}
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{Kind: input.Kind, URL: upstream.URL + "/reference/" + completion.Ticket, Mime: input.Mime, Bytes: input.Bytes, SHA256: input.SHA256})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			mu.Lock()
			posts++
			if err := json.NewDecoder(r.Body).Decode(&submitted); err != nil {
				t.Error(err)
			}
			ref := submitted.TaskRef
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: ref, MediaType: "video", Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic response"}})
		default:
			t.Errorf("unexpected synthetic request %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	defer upstream.Close()
	operation := "reference_to_video"
	if ordinary {
		operation = ""
	}
	rate := points.Rate{ModelKey: "beeftv::fixture-video", Resolution: "720p", PointsPerSecond: 27, ReferenceRates: []points.VideoReferenceRate{{Operation: operation, ReferenceImages: 5, ReferenceVideos: 1, ReferenceAudios: 1, PointsPerSecond: 27}}}
	if _, err := points.New(f.db).Save(0, []points.Rate{rate}, "fixture"); err != nil {
		t.Fatal(err)
	}
	var task model.Task
	var charge model.TeamGenerationCharge
	if err := f.db.Transaction(func(tx *gorm.DB) error {
		target, counts, err := f.plan(tx)
		if err != nil {
			return err
		}
		priceTarget := points.Target{Kind: "video", ModelKey: target.ModelKey, ReferenceImages: counts[0], ReferenceVideos: counts[1], ReferenceAudios: counts[2], Parameters: map[string]string{"size": "16:9", "seconds": "5", "vquality": "720p", "generateAudio": "false", "videoFrameOperation": operation}}
		price, err := points.New(tx).Quote(priceTarget)
		if err != nil {
			return err
		}
		if err := applyCharacterQuoteReferences(&target, &price); err != nil {
			return err
		}
		charge = model.TeamGenerationCharge{ID: "charge", TeamID: f.group.ID, MemberID: f.member.ID, CanvasID: "canvas", NodeID: "target", TaskID: "task", OperationID: "operation", Status: "reserved", Kind: "video", ModelKey: target.ModelKey, RouteRun: 1, ConfigRevision: 0, Resolution: price.Resolution, AspectRatio: price.AspectRatio, DurationMs: price.DurationMs, Points: price.Points, MediaReferenceSnapshot: price.MediaReferenceSnapshot}
		frozen = target.TeamCharacterContext
		frozen.ProofHash, err = teamMediaCharacterProofHash(charge, frozen)
		if err != nil {
			return err
		}
		charge.MediaCharacterProofHash = frozen.ProofHash
		version := "fixture-version"
		config := map[string]any{"model": "fixture-video", "credentialRef": beeftv.CredentialRef, "mediaProtocolVersion": beeftv.MediaProtocolVersion, "baseUrl": upstream.URL, "apiKey": "fixture", "size": "16:9", "videoSeconds": "5", "vquality": "720p", "videoGenerateAudio": "false", "count": "1", "videoCapabilitiesVersion": version, "capabilityConfig": f.profile}
		input, err := operations.BuildGenerationTaskInput(f.group.ID, target, nil, config, repository.New(tx).Resource)
		if err != nil {
			return err
		}
		input["metadata"].(map[string]any)["clientOperationId"] = "task-operation"
		encoded, err := json.Marshal(input)
		if err != nil {
			return err
		}
		op, expires := "task-operation", time.Now().Add(time.Hour)
		task = model.Task{ID: "task", UserID: f.group.ID, ProjectID: "canvas", Type: "canvas_video", Status: model.TaskStatusRunning, RouteRun: 1, Prompt: strings.TrimSpace(frozen.EffectivePrompt), ClientOperationID: &op, InputJSON: string(encoded), LeaseOwner: "worker", LeaseExpiresAt: &expires}
		if err := tx.Create(&task).Error; err != nil {
			return err
		}
		return tx.Create(&charge).Error
	}); err != nil {
		t.Fatal(err)
	}
	attempt := &model.RouteAttempt{ID: "attempt", TaskID: task.ID, RouteRun: 1, AttemptNumber: 1, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
	if err := f.db.Create(attempt).Error; err != nil {
		t.Fatal(err)
	}
	ports := &characterVideoPorts{characterManagedPorts: &characterManagedPorts{validator: f.g}}
	if scenario == "missing-validator" {
		ports.validator = nil
	}
	switch scenario {
	case "member-revoked":
		if err := f.db.Model(&model.TeamMember{}).Where("id = ?", f.member.ID).Update("active", false).Error; err != nil {
			t.Fatal(err)
		}
	case "changed-bytes":
		changed := append([]byte(nil), f.bytes["a"]...)
		changed[len(changed)-1] ^= 1
		if _, err := f.local.ResourceService().WriteObject(f.media["a"], "", bytes.NewReader(changed)); err != nil {
			t.Fatal(err)
		}
	case "changed-task":
		if err := f.db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", task.InputJSON+" ").Error; err != nil {
			t.Fatal(err)
		}
	case "refunded":
		if err := f.db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("status", "refunded").Error; err != nil {
			t.Fatal(err)
		}
	case "capability-shrunk":
		f.profile.Video.References.MaxImages = 4
		f.updateProfile(t)
	case "version-changed":
		version := "updated-version"
		f.catalog.Channels[0].Models[0].VideoCapabilitiesVersion = &version
	}
	attempts := mediaattempt.New(mediaattempt.Dependencies{Repository: repository.New(f.db), Secrets: localcrypto.TaskCodec{DataDir: t.TempDir()}, Runtime: ports})
	runtime := generation.Runtime{TeamPricing: generation.NewTeamPricingGuard(repository.New(f.db)), Resources: characterManagedResources{local: f.local}, Limits: ports, Images: ports, Receipts: ports, ManagedMedia: attempts.ManagedPort(), Call: generation.CallMeta{UserID: task.UserID, TaskID: task.ID, ProjectID: task.ProjectID, TaskType: task.Type, RequestKind: "create"}, Endpoints: generation.Endpoints{BeefTVVideoBaseURL: upstream.URL}}
	ctx := generation.WithRuntime(context.Background(), runtime)
	ctx = context.WithValue(mediaattempt.WithAttempt(ctx, attempt), mediaattempt.TaskContext{}, task)
	var input generation.Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
		t.Fatal(err)
	}
	if scenario == "wrong-order" {
		input.Metadata["videoReferenceOrder"] = []any{"role-a", "clip-node", "voice-node", "role-b", "plain-node"}
	} else if scenario == "injected-frame" {
		input.Metadata["videoStartFrameNodeId"] = "role-a"
	}
	_, err := generation.Execute(ctx, input)
	if scenario != "allowed" {
		mu.Lock()
		defer mu.Unlock()
		expectedTickets := 0
		if strings.HasSuffix(scenario, "after-upload") {
			expectedTickets = len(frozen.References)
		}
		if err == nil || posts != 0 || tickets != expectedTickets {
			t.Fatalf("%s crossed its media fence: tickets=%d posts=%d err=%v", scenario, tickets, posts, err)
		}
		return
	}
	var terminal *beeftv.MediaTaskError
	if !errors.As(err, &terminal) {
		t.Fatalf("synthetic task did not reach the upstream: %v", err)
	}
	mu.Lock()
	defer mu.Unlock()
	if posts != 1 || tickets != len(frozen.References) || submitted.Operation != "reference_to_video" || submitted.Input.Prompt != frozen.EffectivePrompt || len(submitted.Input.References) != len(frozen.References) || charge.Points != 135 {
		t.Fatalf("submitted plan mismatch: posts=%d tickets=%d refs=%d points=%d", posts, tickets, len(submitted.Input.References), charge.Points)
	}
	for index, ref := range frozen.References {
		ticket := fmt.Sprintf("ticket-%d", index+1)
		upload, data := uploads[ticket], objects[ticket]
		emitted := submitted.Input.References[index]
		if upload.Kind != ref.Kind || upload.Mime != ref.MIME || upload.Bytes != ref.Bytes || upload.SHA256 != ref.SHA256 || int64(len(data)) != ref.Bytes || !bytes.Equal(data, f.bytes[characterFixtureName(f, ref.StorageKey)]) || emitted.Kind != ref.Kind || emitted.Role != "reference" || emitted.URL != upstream.URL+"/reference/"+ticket {
			t.Fatalf("slot %d differed from the paid plan: kind=%s role=%s", index, emitted.Kind, emitted.Role)
		}
	}
}

func characterFixtureName(f *characterVideoFixture, key string) string {
	for name, resource := range f.media {
		if "resource:"+resource.ID == key {
			return name
		}
	}
	return ""
}

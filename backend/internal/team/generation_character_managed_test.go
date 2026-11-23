package team

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/localcrypto"
	"infinite-canvas/backend/internal/mediaattempt"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"
	localtask "infinite-canvas/backend/internal/task"

	"gorm.io/gorm"
)

type characterManagedBinder struct{ local *app.Service }
type characterManagedDomain struct{ operations.Domain }

func (b characterManagedBinder) BindDomain(tx *gorm.DB) operations.Domain {
	return characterManagedDomain{Domain: b.local.BindDomain(tx)}
}

func (b characterManagedBinder) TeamTextDomainBinder() operations.DomainBinder {
	return b.local.TeamTextDomainBinder()
}

func (characterManagedDomain) ResolveAssistantGenerationModel(kind, selected string) (operations.AssistantGenerationModel, error) {
	if kind != "image" || selected != "beeftv::fixture-image" {
		return operations.AssistantGenerationModel{}, errors.New("unexpected synthetic model")
	}
	return operations.AssistantGenerationModel{ModelKey: selected, Revision: 7}, nil
}

type characterManagedResources struct {
	generation.ResourcePort
	local *app.Service
}

func (r characterManagedResources) Lookup(userID, id string) (generation.ResourceInfo, error) {
	resource, err := r.local.Resource(userID, id)
	if err != nil {
		return generation.ResourceInfo{}, err
	}
	return generation.ResourceInfo{ID: resource.ID, UserID: resource.UserID, Kind: resource.Kind, Status: string(resource.Status), MimeType: resource.MimeType, Size: resource.Size}, nil
}

func (r characterManagedResources) Open(userID, id string) (generation.ResourceInfo, io.ReadCloser, error) {
	resource, body, err := r.local.ResourceService().Open(userID, id)
	if err != nil {
		return generation.ResourceInfo{}, nil, err
	}
	return generation.ResourceInfo{ID: resource.ID, UserID: resource.UserID, Kind: resource.Kind, Status: string(resource.Status), MimeType: resource.MimeType, Size: resource.Size}, body, nil
}

type characterManagedPorts struct {
	generation.LimitsPort
	generation.ImageSubmissionPort
	validator generation.TeamMediaSkillSendPort
}

func (p *characterManagedPorts) IsDraining() bool  { return false }
func (p *characterManagedPorts) Go(fn func()) bool { go fn(); return true }
func (p *characterManagedPorts) ForTask(ctx context.Context, task model.Task) context.Context {
	return generation.WithCallMeta(ctx, generation.CallMeta{UserID: task.UserID, TaskID: task.ID, ProjectID: task.ProjectID, TaskType: task.Type, RequestKind: "create"})
}
func (*characterManagedPorts) Bind(ctx context.Context, call generation.CallMeta) context.Context {
	return generation.WithCallMeta(ctx, call)
}
func (*characterManagedPorts) Receipts(ctx context.Context) context.Context { return ctx }
func (*characterManagedPorts) HasAccounting() bool                          { return false }
func (p *characterManagedPorts) TeamMediaSkillSendPort() generation.TeamMediaSkillSendPort {
	return p.validator
}
func (*characterManagedPorts) Observe(generation.TransportObservation)   {}
func (*characterManagedPorts) NotifyPoll(context.Context, string, error) {}
func (*characterManagedPorts) SyncProgress(string, []byte)               {}

func TestTeamCharacterManagedImageSendFence(t *testing.T) {
	for _, scenario := range []string{"allowed", "missing-validator", "member-revoked", "changed-bytes", "changed-task", "refunded", "recovery-allowed", "recovery-member-revoked", "recovery-changed-bytes", "recovery-no-actor", "recovery-changed-task"} {
		t.Run(scenario, func(t *testing.T) {
			t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
			picture := artCritiqueTestPNG(t, 42)
			var mu sync.Mutex
			var ticket beeftv.UploadRequest
			var uploaded []byte
			var request beeftv.MediaRequest
			var postBodies [][]byte
			var postKeys []string
			var tickets, posts, queries int
			var upstream *httptest.Server
			upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				w.Header().Set("Content-Type", "application/json")
				switch {
				case r.Method == http.MethodGet && r.URL.Path == "/v1/models":
					w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
					_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"image"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
					mu.Lock()
					tickets++
					if err := json.NewDecoder(r.Body).Decode(&ticket); err != nil {
						t.Error(err)
					}
					mu.Unlock()
					_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "fixture", UploadURL: upstream.URL + "/put", UploadMethod: "PUT"})
				case r.Method == http.MethodPut && r.URL.Path == "/put":
					body, _ := io.ReadAll(r.Body)
					mu.Lock()
					uploaded = body
					mu.Unlock()
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
					mu.Lock()
					current := ticket
					mu.Unlock()
					_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{Kind: "image", URL: upstream.URL + "/reference", Mime: current.Mime, Bytes: current.Bytes, SHA256: current.SHA256})
				case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
					body, _ := io.ReadAll(r.Body)
					mu.Lock()
					posts++
					postBodies = append(postBodies, body)
					postKeys = append(postKeys, r.Header.Get("Idempotency-Key"))
					if err := json.Unmarshal(body, &request); err != nil {
						t.Error(err)
					}
					ref := request.TaskRef
					mu.Unlock()
					if strings.HasPrefix(scenario, "recovery-") {
						_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: ref, MediaType: "image", Status: "queued"})
					} else {
						_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: ref, MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic response"}})
					}
				case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
					mu.Lock()
					queries++
					ref := request.TaskRef
					mu.Unlock()
					if strings.HasPrefix(scenario, "recovery-") {
						w.WriteHeader(http.StatusNotFound)
						_, _ = w.Write([]byte(`{"error":{"code":"media_task_not_found","category":"unknown","message":"fixture"}}`))
					} else {
						_ = json.NewEncoder(w).Encode(beeftv.MediaTask{TaskRef: ref, MediaType: "image", Status: "failed", Error: &beeftv.MediaTaskError{Message: "synthetic response"}})
					}
				default:
					t.Errorf("unexpected synthetic request %s %s", r.Method, r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer upstream.Close()
			members, db, group, owner := fixture(t)
			_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
			if err != nil {
				t.Fatal(err)
			}
			member, token, err := members.Join(invite, "managed-character-editor", "fixture", "fixture-password")
			if err != nil {
				t.Fatal(err)
			}
			dir := t.TempDir()
			local := app.NewLocal(repository.New(db), dir)
			t.Cleanup(func() { _ = local.Close() })
			resource, err := local.ResourceService().UploadLocalFile(group.ID, "character.png", int64(len(picture)), "image", 2, 2, 0, bytes.NewReader(picture))
			if err != nil {
				t.Fatal(err)
			}
			doc := map[string]any{"nodes": []any{
				map[string]any{"id": "character-node", "type": "image", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
				map[string]any{"id": "target", "type": "image", "metadata": map[string]any{"model": "beeftv::fixture-image", "prompt": "绘制 @[node:character-node]", "size": "1024x1024", "quality": "medium", "count": "1", "taskId": "task", "taskClientOperationId": "task-operation", "status": "loading"}},
			}, "connections": []any{map[string]any{"fromNodeId": "character-node", "toNodeId": "target"}}}
			rawDoc, _ := json.Marshal(doc)
			for _, row := range []any{
				&model.CanvasProject{ID: "canvas", UserID: group.ID, Revision: 1, PayloadJSON: string(rawDoc)},
				&model.Asset{ID: "character", UserID: group.ID, Title: "合成角色", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v1"},
				&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"原始设定"}`},
				&model.AssetRepresentation{ID: "appearance", TaskID: "appearance-task", AssetVersionID: "v1", ResourceID: resource.ID, Role: "primary", MediaType: "image"},
			} {
				if err := db.Create(row).Error; err != nil {
					t.Fatal(err)
				}
			}
			g := NewGeneration(db, characterManagedBinder{local: local}, local.TaskService())
			var task model.Task
			var charge model.TeamGenerationCharge
			if err := db.Transaction(func(tx *gorm.DB) error {
				domain := g.binder.BindDomain(tx)
				targets, err := operations.GenerationTargets(domain, doc, []string{"target"})
				if err != nil {
					return err
				}
				target := targets[0]
				resources := &characterMediaResources{tx: tx, domain: local.TeamTextDomainBinder().BindDomain(tx), teamID: group.ID}
				frozen, err := prepareCharacterMediaPlan(resources, "canvas", doc, target, nil, false, 2)
				if err != nil {
					return err
				}
				refs := model.TeamMediaReferences{Images: []model.TeamMediaReference{{StorageKey: "resource:" + resource.ID}}}
				charge = model.TeamGenerationCharge{ID: "charge", TeamID: group.ID, MemberID: member.ID, CanvasID: "canvas", NodeID: "target", TaskID: "task", OperationID: "operation", Status: "reserved", Kind: "image", ModelKey: "beeftv::fixture-image", RouteRun: 1, ConfigRevision: 7, Resolution: "1024x1024", Quality: "medium", Points: 8, ImageReferenceSnapshot: model.TeamImageReferenceSnapshot([]string{"resource:" + resource.ID}), MediaReferenceSnapshot: refs.Snapshot()}
				frozen.ProofHash, err = teamMediaCharacterProofHash(charge, frozen)
				if err != nil {
					return err
				}
				charge.MediaCharacterProofHash = frozen.ProofHash
				target.Prompt, target.TeamCharacterContext = frozen.EffectivePrompt, frozen
				config := map[string]any{"model": "fixture-image", "credentialRef": beeftv.CredentialRef, "mediaProtocolVersion": beeftv.MediaProtocolVersion, "baseUrl": upstream.URL, "apiKey": "fixture", "size": "1024x1024", "quality": "medium", "count": "1"}
				input, err := operations.BuildGenerationTaskInput(group.ID, target, nil, config, repository.New(tx).Resource)
				if err != nil {
					return err
				}
				input["metadata"].(map[string]any)["clientOperationId"] = "task-operation"
				encoded, err := json.Marshal(input)
				if err != nil {
					return err
				}
				op, expires := "task-operation", time.Now().Add(time.Hour)
				task = model.Task{ID: "task", UserID: group.ID, ProjectID: "canvas", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1, Prompt: strings.TrimSpace(frozen.EffectivePrompt), ClientOperationID: &op, InputJSON: string(encoded), LeaseOwner: "worker", LeaseExpiresAt: &expires}
				if err := tx.Create(&task).Error; err != nil {
					return err
				}
				return tx.Create(&charge).Error
			}); err != nil {
				t.Fatal(err)
			}
			attempt := &model.RouteAttempt{ID: "attempt", TaskID: task.ID, RouteRun: 1, AttemptNumber: 1, ChannelID: beeftv.ChannelID, Status: "dispatching", DispatchState: "not_sent", StartedAt: time.Now()}
			if err := db.Create(attempt).Error; err != nil {
				t.Fatal(err)
			}
			ports := &characterManagedPorts{validator: g}
			if scenario == "missing-validator" {
				ports.validator = nil
			}
			switch scenario {
			case "member-revoked":
				if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", false).Error; err != nil {
					t.Fatal(err)
				}
			case "changed-bytes":
				changed := append([]byte(nil), picture...)
				changed[len(changed)-1] ^= 1
				if _, err := local.ResourceService().WriteObject(resource, "", bytes.NewReader(changed)); err != nil {
					t.Fatal(err)
				}
			case "changed-task":
				if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", task.InputJSON+" ").Error; err != nil {
					t.Fatal(err)
				}
			case "refunded":
				if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Update("status", "refunded").Error; err != nil {
					t.Fatal(err)
				}
			}
			attempts := mediaattempt.New(mediaattempt.Dependencies{Repository: repository.New(db), Secrets: localcrypto.TaskCodec{DataDir: dir}, Runtime: ports})
			runtime := generation.Runtime{TeamPricing: generation.NewTeamPricingGuard(repository.New(db)), Resources: characterManagedResources{local: local}, Limits: ports, Images: ports, Receipts: ports, ManagedMedia: attempts.ManagedPort(), Call: generation.CallMeta{UserID: task.UserID, TaskID: task.ID, ProjectID: task.ProjectID, TaskType: task.Type, RequestKind: "create"}, Endpoints: generation.Endpoints{BeefTVVideoBaseURL: upstream.URL}}
			ctx := generation.WithRuntime(context.Background(), runtime)
			ctx = context.WithValue(mediaattempt.WithAttempt(ctx, attempt), mediaattempt.TaskContext{}, task)
			var input generation.Input
			if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
				t.Fatal(err)
			}
			sendCtx := ctx
			if strings.HasPrefix(scenario, "recovery-") {
				var cancel context.CancelFunc
				sendCtx, cancel = context.WithTimeout(ctx, time.Second)
				defer cancel()
			}
			_, err = generation.Execute(sendCtx, input)
			mu.Lock()
			gotTickets, gotPosts := tickets, posts
			gotUpload := append([]byte(nil), uploaded...)
			gotTicket, gotRequest := ticket, request
			mu.Unlock()
			if scenario != "allowed" && !strings.HasPrefix(scenario, "recovery-") {
				if err == nil || gotTickets != 0 || gotPosts != 0 {
					t.Fatalf("%s crossed the upload or send fence: tickets=%d posts=%d err=%v", scenario, gotTickets, gotPosts, err)
				}
				return
			}
			var failure *beeftv.MediaTaskError
			digest := sha256.Sum256(picture)
			if (scenario == "allowed" && !errors.As(err, &failure)) || (scenario != "allowed" && err == nil) || gotTickets != 1 || gotPosts != 1 || !bytes.Equal(gotUpload, picture) || gotTicket.SHA256 != hex.EncodeToString(digest[:]) || gotTicket.Mime != "image/png" || gotRequest.Input.Prompt != input.Prompt || len(gotRequest.Input.References) != 1 {
				t.Fatalf("authorized frozen character was not sent exactly once: tickets=%d posts=%d err=%v", gotTickets, gotPosts, err)
			}
			if strings.HasPrefix(scenario, "recovery-") {
				task.Status, task.Stage, task.LeaseOwner = model.TaskStatusFailed, "submission_unknown", "manual-recovery:fixture"
				expires := time.Now().Add(time.Minute)
				task.LeaseExpiresAt = &expires
				if err := db.Save(&task).Error; err != nil {
					t.Fatal(err)
				}
				if err := db.Model(attempt).Update("dispatch_state", "submission_unknown").Error; err != nil {
					t.Fatal(err)
				}
				switch scenario {
				case "recovery-member-revoked":
					if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", false).Error; err != nil {
						t.Fatal(err)
					}
				case "recovery-changed-bytes":
					changed := append([]byte(nil), picture...)
					changed[len(changed)-1] ^= 1
					if _, err := local.ResourceService().WriteObject(resource, "", bytes.NewReader(changed)); err != nil {
						t.Fatal(err)
					}
				case "recovery-changed-task":
					if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", task.InputJSON+" ").Error; err != nil {
						t.Fatal(err)
					}
				}
				recovery := localtask.WithManualRecovery(ctx)
				if scenario != "recovery-no-actor" {
					recovery = localtask.WithTeamManualRecovery(recovery, task.UserID, task.ID, charge.ID, member.ID, secretHash(token), task.RouteRun)
				}
				_, resubmitted, recoverErr := attempts.ResolveMissingManagedSubmission(recovery, task)
				mu.Lock()
				defer mu.Unlock()
				if scenario == "recovery-allowed" {
					if recoverErr != nil || !resubmitted || posts != 2 || postKeys[0] == "" || postKeys[0] != postKeys[1] || !bytes.Equal(postBodies[0], postBodies[1]) {
						t.Fatalf("authorized recovery changed the original operation: posts=%d err=%v", posts, recoverErr)
					}
				} else if recoverErr == nil || resubmitted || posts != 1 {
					t.Fatalf("%s crossed the recovery fence: posts=%d err=%v", scenario, posts, recoverErr)
				}
				return
			}
			if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", false).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = generation.Execute(ctx, input)
			mu.Lock()
			defer mu.Unlock()
			if posts != 1 || tickets != 1 || queries != 1 {
				t.Fatalf("receipt lookup repeated send or upload: tickets=%d posts=%d queries=%d", tickets, posts, queries)
			}
		})
	}
}

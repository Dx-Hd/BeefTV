package app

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
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"
	"infinite-canvas/backend/internal/workspace"

	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func TestTeamCharacterAudioWorker(t *testing.T) {
	for _, tc := range []struct {
		name         string
		sample, lost bool
		mode         string
	}{
		{"voice", false, false, ""}, {"sample", true, false, ""}, {"voice_recovery", false, true, ""}, {"sample_recovery", true, true, ""},
		{"sample_receipt_only", true, true, "receipt"}, {"missing_validator", true, false, "validator"}, {"changed_live_capability", true, false, "capability"}, {"sample_advanced", true, false, "advanced"},
	} {
		t.Run(tc.name, func(t *testing.T) { testTeamCharacterAudioWorker(t, tc.sample, tc.lost, tc.mode) })
	}
}

func testTeamCharacterAudioWorker(t *testing.T, sample, lost bool, mode string) {
	t.Helper()
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	audio, err := os.ReadFile("testdata/managed-audio-fixture.mp3")
	if err != nil {
		t.Fatal(err)
	}
	capability := beeftv.MediaCapability{Operations: []string{"synthesize"}, Options: []string{"voice", "speed", "pitch", "volume"}, ReferenceKinds: []string{"audio"}, MaxOutputs: 1}
	var mu sync.Mutex
	var posts, uploads int
	var bodies [][]byte
	var keys []string
	var submitted beeftv.MediaRequest
	var receiptVisible bool
	var ticket beeftv.UploadRequest
	var uploaded []byte
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Type", "application/json")
		origin := upstream.URL
		switch {
		case r.URL.Path == "/api/oauth/device/code":
			_ = json.NewEncoder(w).Encode(map[string]any{"device_code": "fixture", "user_code": "ABCD-EFGH", "verification_uri": origin + "/desktop-auth", "expires_in": 60, "interval": 1})
		case r.URL.Path == "/api/oauth/device/token":
			_ = json.NewEncoder(w).Encode(map[string]any{"api_key": "fixture-key", "base_url": origin + "/v1", "token_id": 101, "market": "enterprise", "group": "enterprise", "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/oauth/device/complete":
			_ = json.NewEncoder(w).Encode(map[string]any{"success": true})
		case r.URL.Path == "/v1/beeftv/connection":
			_ = json.NewEncoder(w).Encode(map[string]any{"market": "enterprise", "token_id": 101, "account": map[string]any{"id": 7, "username": "fixture"}})
		case r.URL.Path == "/api/enterprise/catalog":
			http.NotFound(w, r)
		case r.URL.Path == "/v1/models":
			w.Header().Set(beeftv.MediaProtocolHeader, beeftv.MediaProtocolVersion)
			mu.Lock()
			currentCapability := capability
			mu.Unlock()
			_ = json.NewEncoder(w).Encode(map[string]any{"media_protocol": beeftv.MediaDiscovery{Version: beeftv.MediaProtocolVersion, SupportedMediaTypes: []string{"audio"}, TaskSubmitURL: "/v1/media/tasks", TaskQueryURLTemplate: "/v1/media/tasks/{task_ref}", UploadsURL: "/v1/media/uploads"}, "data": []any{map[string]any{"id": "fixture-speech", "media_capabilities_version": "fixture-v1", "media_capabilities": map[string]any{"audio": currentCapability}}}})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads":
			mu.Lock()
			uploads++
			err := json.NewDecoder(r.Body).Decode(&ticket)
			mu.Unlock()
			if err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "ticket", UploadURL: origin + "/upload", UploadMethod: "PUT"})
		case r.Method == http.MethodPut && r.URL.Path == "/upload":
			data, _ := io.ReadAll(r.Body)
			mu.Lock()
			uploaded = data
			mu.Unlock()
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/uploads/complete":
			mu.Lock()
			item := ticket
			data := append([]byte(nil), uploaded...)
			mu.Unlock()
			digest := sha256.Sum256(data)
			if int64(len(data)) != item.Bytes || hex.EncodeToString(digest[:]) != item.SHA256 {
				t.Error("upload differs from frozen bytes")
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{URL: origin + "/reference.mp3", Kind: item.Kind, Mime: item.Mime, Bytes: item.Bytes, SHA256: item.SHA256})
		case r.Method == http.MethodPost && r.URL.Path == "/v1/media/tasks":
			body, _ := io.ReadAll(r.Body)
			mu.Lock()
			posts++
			bodies = append(bodies, body)
			keys = append(keys, r.Header.Get("Idempotency-Key"))
			err := json.Unmarshal(body, &submitted)
			ref := submitted.TaskRef
			drop := lost && posts == 1
			mu.Unlock()
			if err != nil {
				t.Error(err)
			}
			if drop {
				conn, _, err := w.(http.Hijacker).Hijack()
				if err != nil {
					t.Error(err)
					return
				}
				_ = conn.Close()
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "audio", "status": "completed", "outputs": []any{map[string]any{"kind": "audio", "url": origin + "/result.mp3"}}, "billing_state": "settled", "usage_state": "completed"})
		case r.Method == http.MethodGet && strings.HasPrefix(r.URL.Path, "/v1/media/tasks/"):
			mu.Lock()
			ref := submitted.TaskRef
			missing := lost && posts == 1 && !receiptVisible
			mu.Unlock()
			if missing {
				w.WriteHeader(http.StatusNotFound)
				_, _ = w.Write([]byte(`{"error":{"code":"media_task_not_found","category":"unknown","message":"not established"}}`))
				return
			}
			_ = json.NewEncoder(w).Encode(map[string]any{"task_ref": ref, "media_type": "audio", "status": "completed", "outputs": []any{map[string]any{"kind": "audio", "url": origin + "/result.mp3"}}, "billing_state": "settled", "usage_state": "completed"})
		case r.URL.Path == "/result.mp3":
			w.Header().Set("Content-Type", "audio/mpeg")
			_, _ = w.Write(audio)
		default:
			t.Errorf("unexpected synthetic path %s %s", r.Method, r.URL.Path)
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	t.Setenv(beeftv.TestOriginEnv, upstream.URL)
	dir := t.TempDir()
	store, err := workspace.NewProviderConfig(dir)
	if err != nil {
		t.Fatal(err)
	}
	connection, err := beeftv.New(beeftv.Options{DataDir: dir, Origin: upstream.URL, Provider: store, HTTPClient: upstream.Client(), OpenURL: func(string) error { return nil }, Sleep: func(time.Duration) {}, FetchCatalog: func(string, string) ([]beeftv.CatalogModel, error) {
		return []beeftv.CatalogModel{{ID: "fixture-speech", MediaCapabilitiesVersion: "fixture-v1", MediaCapabilities: map[string]beeftv.MediaCapability{"audio": capability}}}, nil
	}})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(connection.Close)
	if _, err := connection.Start(context.Background()); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(5 * time.Second)
	for connection.Status().State != beeftv.StateConnected && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if connection.Status().State != beeftv.StateConnected {
		t.Fatal("synthetic connection failed")
	}
	svc, db := newManagedImageDirectService(t, filepath.Join(dir, "team.db"), dir)
	db.Logger = logger.Default.LogMode(logger.Silent)
	defer closeDB(t, db)
	t.Cleanup(func() { _ = svc.Close() })
	svc.SetBeefTV(connection)
	if err := db.Create(&model.Workspace{ID: "owner", Name: "owner"}).Error; err != nil {
		t.Fatal(err)
	}
	teams := team.New(db)
	group, err := teams.Create("owner", "合成团队")
	if err != nil {
		t.Fatal(err)
	}
	owner := team.Principal{WorkspaceID: "owner"}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	_, invite, err := teams.Invite(group.ID, owner, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := teams.Join(invite, "character-audio-editor", "编辑", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	resource, err := svc.ResourceService().UploadLocalFile(group.ID, "sample.mp3", int64(len(audio)), "audio", 0, 0, 1000, bytes.NewReader(audio))
	if err != nil {
		t.Fatal(err)
	}
	profile := model.VoiceProfile{ID: "voice", UserID: group.ID, Status: "active", Provider: "openai_compatible", VoiceKey: "narrator", CompatibleModelsJSON: `[]`}
	if sample {
		profile.Provider, profile.VoiceKey, profile.SampleResourceID = "user_upload", "sample:"+resource.ID, resource.ID
	}
	for _, row := range []any{
		&model.Asset{ID: "character", UserID: group.ID, Title: "合成角色", Kind: "entity", Category: model.AssetCategoryCharacter, PrimaryVersionID: "v1"},
		&model.AssetVersion{ID: "v1", AssetID: "character", Version: 1, DefinitionJSON: `{"role":"人物"}`},
		&profile, &model.CharacterVoiceBinding{ID: "binding", AssetVersionID: "v1", VoiceProfileID: "voice"},
	} {
		if err := db.Create(row).Error; err != nil {
			t.Fatal(err)
		}
	}
	document := map[string]any{"id": "canvas", "revision": 0, "title": "配音", "nodes": []any{
		map[string]any{"id": "role", "type": "text", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "character"}},
		map[string]any{"id": "target", "type": "audio", "metadata": map[string]any{"model": "beeftv::fixture-speech", "prompt": "你好🙂", "audioVoice": "untrusted", "audioFormat": "mp3", "audioSpeed": "1", "audioPitch": "0", "audioVolume": "1"}},
	}, "connections": []any{map[string]any{"fromNodeId": "role", "toNodeId": "target"}}}
	if mode == "advanced" {
		metadata := document["nodes"].([]any)[1].(map[string]any)["metadata"].(map[string]any)
		metadata["audioSpeed"], metadata["audioPitch"], metadata["audioVolume"] = "1.5", "2", "0.8"
	}
	raw, err := json.Marshal(document)
	if err != nil {
		t.Fatal(err)
	}
	workbench := team.NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	if _, err := workbench.CreateCanvas(token, raw); err != nil {
		t.Fatal(err)
	}
	voice, refs, wantPoints := "narrator", 0, int64(3)
	if sample {
		voice, refs, wantPoints = "auto", 1, 6
	}
	rate := points.AudioRate{ModelKey: "beeftv::fixture-speech", Voice: voice, Format: "mp3", PointsPerThousand: 1000}
	pricing := points.New(db)
	if _, err := pricing.SaveAudioRates(0, []points.AudioRate{rate}, "owner"); err != nil {
		t.Fatal(err)
	}
	service := team.NewGeneration(db, svc, svc.TaskService())
	svc.SetTeamMediaSkillSendPort(service)
	if !sample && !lost && mode == "" {
		if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("voice_key", "SAMPLE:foreign").Error; err != nil {
			t.Fatal(err)
		}
		if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationMode) {
			t.Fatalf("sample identifier accepted as a voice: %v", err)
		}
		if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("voice_key", profile.VoiceKey).Error; err != nil {
			t.Fatal(err)
		}
	}
	if sample && !lost && mode == "" {
		var saved model.CanvasProject
		if err := db.Where("id = ? AND user_id = ?", "canvas", group.ID).First(&saved).Error; err != nil {
			t.Fatal(err)
		}
		for _, tc := range []struct {
			name   string
			change func(map[string]any)
		}{
			{"role mention", func(doc map[string]any) {
				doc["nodes"].([]any)[1].(map[string]any)["metadata"].(map[string]any)["prompt"] = "@角色1 你好"
			}},
			{"node mention", func(doc map[string]any) {
				doc["nodes"].([]any)[1].(map[string]any)["metadata"].(map[string]any)["prompt"] = "@[node:role] 你好"
			}},
			{"instructions", func(doc map[string]any) {
				doc["nodes"].([]any)[1].(map[string]any)["metadata"].(map[string]any)["audioInstructions"] = "轻声"
			}},
			{"extra audio", func(doc map[string]any) {
				doc["nodes"] = append(doc["nodes"].([]any), map[string]any{"id": "extra", "type": "audio", "metadata": map[string]any{"storageKey": "resource:" + resource.ID}})
				doc["connections"] = append(doc["connections"].([]any), map[string]any{"fromNodeId": "extra", "toNodeId": "target"})
			}},
		} {
			var changed map[string]any
			if err := json.Unmarshal([]byte(saved.PayloadJSON), &changed); err != nil {
				t.Fatal(err)
			}
			tc.change(changed)
			body, _ := json.Marshal(changed)
			if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", string(body)).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := service.Quote(token, "canvas", "target"); err == nil {
				t.Fatalf("%s was accepted", tc.name)
			}
		}
		if err := db.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ?", "canvas", group.ID).Update("payload_json", saved.PayloadJSON).Error; err != nil {
			t.Fatal(err)
		}
		for _, tc := range []struct {
			column string
			value  any
		}{{"instructions", "轻声"}} {
			if err := db.Model(&model.CharacterVoiceBinding{}).Where("id = ?", "binding").Update(tc.column, tc.value).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationMode) {
				t.Fatalf("unpriced binding instructions accepted: %v", err)
			}
			if err := db.Model(&model.CharacterVoiceBinding{}).Where("id = ?", "binding").Update(tc.column, "").Error; err != nil {
				t.Fatal(err)
			}
		}
		for _, tc := range []struct {
			column         string
			value, restore any
		}{
			{"user_id", "another-team", group.ID},
			{"status", "disabled", "active"},
			{"compatible_models_json", `["other-model"]`, `[]`},
			{"voice_key", "sample:foreign", profile.VoiceKey},
		} {
			if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update(tc.column, tc.value).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationMode) {
				t.Fatalf("invalid voice %s accepted: %v", tc.column, err)
			}
			if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update(tc.column, tc.restore).Error; err != nil {
				t.Fatal(err)
			}
		}
	}
	if sample {
		if _, err := service.Quote(token, "canvas", "target"); !errors.Is(err, team.ErrGenerationPricing) {
			t.Fatalf("unpriced sample accepted: %v", err)
		}
		advanced := points.AudioAdvancedRate{AudioSpeed: "1", AudioPitch: "0", AudioVolume: "1", ReferenceAudios: 1, PointsPerThousand: 2000}
		if mode == "advanced" {
			advanced.AudioSpeed, advanced.AudioPitch, advanced.AudioVolume = "1.5", "2", "0.8"
		}
		rate.AdvancedRates = []points.AudioAdvancedRate{advanced}
		if _, err := pricing.SaveAudioRates(1, []points.AudioRate{rate}, "owner"); err != nil {
			t.Fatal(err)
		}
	}
	quote, err := service.Quote(token, "canvas", "target")
	if err != nil || quote.AudioCharacter == nil || quote.AudioCharacter.NodeID != "role" || quote.AudioCharacter.UsesSample != sample || !reflect.DeepEqual(quote.ReferenceNodeIDs, []string{"role"}) || quote.Pricing.AudioVoice != voice || quote.Pricing.ReferenceAudios != refs || quote.Pricing.Points != wantPoints || quote.EffectivePrompt != "你好🙂" || quote.PromptFingerprint == "" {
		t.Fatalf("quote mismatch: %+v %v", quote, err)
	}
	encoded, _ := json.Marshal(quote)
	if strings.Contains(string(encoded), resource.ID) || strings.Contains(string(encoded), "sample:") {
		t.Fatal("quote disclosed private sample")
	}
	request := team.GenerationRequest{OperationID: "character-audio-operation", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, PromptFingerprint: quote.PromptFingerprint}
	if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("timbre", "changed").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.Submit(token, request); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("changed role voice accepted: %v", err)
	}
	if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("timbre", profile.Timbre).Error; err != nil {
		t.Fatal(err)
	}
	if sample {
		changed := append([]byte(nil), audio...)
		changed[len(changed)-1] ^= 1
		if _, err := svc.ResourceService().WriteObject(resource, "", bytes.NewReader(changed)); err != nil {
			t.Fatal(err)
		}
		if _, _, err := service.Submit(token, request); !errors.Is(err, team.ErrGenerationChanged) {
			t.Fatalf("changed sample retained old quote: %v", err)
		}
		if _, err := svc.ResourceService().WriteObject(resource, "", bytes.NewReader(audio)); err != nil {
			t.Fatal(err)
		}
	}
	charge, replayed, err := service.Submit(token, request)
	if err != nil || replayed || charge.Points != wantPoints || charge.AudioVoice != voice || len(charge.MediaCharacterProofHash) != 64 || charge.MediaReferenceSnapshot != quote.Pricing.MediaReferenceSnapshot {
		t.Fatalf("admission failed: %+v %v", charge, err)
	}
	if existing, replayed, err := service.Submit(token, request); err != nil || !replayed || existing.ID != charge.ID {
		t.Fatalf("operation retry created another charge: replayed=%t err=%v", replayed, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input generation.Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.TeamCharacterContext == nil || input.Config.AudioVoice != voice || len(input.ReferenceImages) != 0 || len(input.ReferenceAudios) != refs {
		t.Fatalf("frozen input mismatch: %v", err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.TeamCharacterContext)
	}); err != nil {
		t.Fatalf("initial fence failed: %v", err)
	}
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", false).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.TeamCharacterContext)
	}); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("revoked member passed fence: %v", err)
	}
	if err := db.Model(&model.TeamMember{}).Where("id = ?", member.ID).Update("active", true).Error; err != nil {
		t.Fatal(err)
	}
	refunded := charge
	refunded.Status = "refunded"
	if err := db.Transaction(func(tx *gorm.DB) error {
		return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, refunded, task, input.TeamCharacterContext)
	}); !errors.Is(err, team.ErrGenerationChanged) {
		t.Fatalf("refunded charge passed fence: %v", err)
	}
	if sample {
		changed := append([]byte(nil), audio...)
		changed[len(changed)-1] ^= 1
		if _, err := svc.ResourceService().WriteObject(resource, "", bytes.NewReader(changed)); err != nil {
			t.Fatal(err)
		}
		if err := db.Transaction(func(tx *gorm.DB) error {
			return service.ValidateTeamMediaCharacterSendTx(context.Background(), tx, charge, task, input.TeamCharacterContext)
		}); !errors.Is(err, team.ErrGenerationChanged) {
			t.Fatalf("changed sample passed fence: %v", err)
		}
		if _, err := svc.ResourceService().WriteObject(resource, "", bytes.NewReader(audio)); err != nil {
			t.Fatal(err)
		}
	}
	if mode == "capability" {
		mu.Lock()
		capability.Options = []string{"voice"}
		mu.Unlock()
	}
	if mode == "validator" {
		svc.SetTeamMediaSkillSendPort(nil)
	}
	ctx := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
	duration := 25 * time.Second
	if lost {
		duration = 8 * time.Second
	}
	ctx, cancel := context.WithTimeout(ctx, duration)
	defer cancel()
	outcome := svc.taskWorker().runtime.ProcessOne(ctx)
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	if mode == "capability" || mode == "validator" {
		mu.Lock()
		postCount, uploadCount := posts, uploads
		mu.Unlock()
		if postCount != 0 || uploadCount != 0 || (outcome.Err == nil && task.Status != model.TaskStatusFailed) {
			t.Fatalf("missing proof or changed capability crossed send gate: posts=%d uploads=%d status=%s err=%v", postCount, uploadCount, task.Status, outcome.Err)
		}
		return
	}
	if lost {
		status, err := service.StatusByTask(token, task.ID)
		if err != nil || status.Task != model.TaskStatusFailed || status.Outcome == nil || status.Outcome.Phase != "retrievable" || status.Outcome.Reason != "team_character_audio_recovery_pending" {
			t.Fatalf("lost receipt status: %+v worker=%v err=%v", status, outcome.Err, err)
		}
		if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("status", "disabled").Error; err != nil {
			t.Fatal(err)
		}
		if mode == "receipt" {
			mu.Lock()
			receiptVisible = true
			mu.Unlock()
		}
		recovery := generation.WithEndpoints(context.Background(), generation.Endpoints{BeefTVVideoBaseURL: upstream.URL})
		recovery, stop := context.WithTimeout(recovery, 20*time.Second)
		defer stop()
		if mode == "receipt" {
			status, err = service.RecoverOriginalMedia(recovery, token, task.ID)
			mu.Lock()
			postCount := posts
			mu.Unlock()
			if err != nil || postCount != 1 || status.Task != model.TaskStatusSucceeded || status.Charge.Status != "settled" {
				t.Fatalf("receipt query should not need current voice: posts=%d status=%s err=%v", postCount, status.Task, err)
			}
			assertCharacterAudioCanvasResult(t, db, group.ID, task.ID)
			return
		}
		_, _ = service.RecoverOriginalMedia(recovery, token, task.ID)
		mu.Lock()
		postCount := posts
		mu.Unlock()
		if postCount != 1 {
			t.Fatal("disabled voice crossed recovery fence")
		}
		if err := db.Model(&model.VoiceProfile{}).Where("id = ?", profile.ID).Update("status", "active").Error; err != nil {
			t.Fatal(err)
		}
		if sample {
			var saved model.Task
			if err := db.First(&saved, "id = ?", task.ID).Error; err != nil {
				t.Fatal(err)
			}
			var changed map[string]any
			if err := json.Unmarshal([]byte(saved.InputJSON), &changed); err != nil {
				t.Fatal(err)
			}
			changed["config"].(map[string]any)["audioVoice"] = "narrator"
			body, _ := json.Marshal(changed)
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", string(body)).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recovery, token, task.ID)
			mu.Lock()
			changedPosts := posts
			mu.Unlock()
			if changedPosts != 1 {
				t.Fatal("changed input crossed original recovery fence")
			}
			if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("input_json", saved.InputJSON).Error; err != nil {
				t.Fatal(err)
			}
			attempt, err := svc.repo.LatestRouteAttempt(task.ID)
			if err != nil {
				t.Fatal(err)
			}
			row, err := svc.repo.ImageSubmission(attempt.ID, task.ID, task.UserID)
			if err != nil {
				t.Fatal(err)
			}
			wire, err := svc.imageSubmissionWire(row)
			if err != nil || wire.TeamTaskInputHash == "" {
				t.Fatal("missing frozen input proof")
			}
			originalCipher := row.RequestCipher
			wire.TeamTaskInputHash = ""
			unwitnessed, err := json.Marshal(wire)
			if err != nil {
				t.Fatal(err)
			}
			cipher, err := svc.encryptSettingSecret(string(unwitnessed))
			if err != nil {
				t.Fatal(err)
			}
			if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", row.AttemptID).Update("request_cipher", cipher).Error; err != nil {
				t.Fatal(err)
			}
			_, _ = service.RecoverOriginalMedia(recovery, token, task.ID)
			mu.Lock()
			changedPosts = posts
			mu.Unlock()
			if changedPosts != 1 {
				t.Fatal("unwitnessed audio crossed original recovery fence")
			}
			if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", row.AttemptID).Update("request_cipher", originalCipher).Error; err != nil {
				t.Fatal(err)
			}
		}
		status, err = service.RecoverOriginalMedia(recovery, token, task.ID)
		if err == nil && status.Task == model.TaskStatusFailed {
			status, err = service.RecoverOriginalMedia(recovery, token, task.ID)
		}
		if err != nil || status.Task != model.TaskStatusSucceeded || status.Charge.Status != "settled" {
			t.Fatalf("original recovery failed: %+v %v", status, err)
		}
	} else if outcome.Err != nil || task.Status != model.TaskStatusSucceeded {
		t.Fatalf("worker failed: status=%s stage=%s error=%s err=%v", task.Status, task.Stage, task.Error, outcome.Err)
	}
	assertCharacterAudioCanvasResult(t, db, group.ID, task.ID)
	mu.Lock()
	defer mu.Unlock()
	wantPosts := 1
	if lost {
		wantPosts = 2
	}
	if posts != wantPosts || uploads != refs || submitted.Operation != "synthesize" || submitted.Input.Prompt != "你好🙂" || len(submitted.Input.References) != refs {
		t.Fatalf("wire mismatch: posts=%d uploads=%d request=%+v", posts, uploads, submitted)
	}
	if sample {
		if _, exists := submitted.Options["voice"]; exists || !bytes.Equal(uploaded, audio) {
			t.Fatal("sample was not used as an owned reference")
		}
	} else if submitted.Options["voice"] != "narrator" {
		t.Fatal("profile voice did not reach upstream")
	}
	if mode == "advanced" && (submitted.Options["speed"] != 1.5 || submitted.Options["pitch"] != float64(2) || submitted.Options["volume"] != 0.8) {
		t.Fatal("advanced audio request differs from priced controls")
	}
	if lost && (len(keys) != 2 || keys[0] == "" || keys[0] != keys[1] || !bytes.Equal(bodies[0], bodies[1])) {
		t.Fatal("recovery changed the original request")
	}
	account, err := teams.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 100-wantPoints {
		t.Fatalf("unexpected balance: %+v %v", account, err)
	}
}

func assertCharacterAudioCanvasResult(t *testing.T, db *gorm.DB, teamID, taskID string) {
	t.Helper()
	var canvas model.CanvasProject
	if err := db.Where("id = ? AND user_id = ?", "canvas", teamID).First(&canvas).Error; err != nil {
		t.Fatal(err)
	}
	var doc map[string]any
	if err := json.Unmarshal([]byte(canvas.PayloadJSON), &doc); err != nil {
		t.Fatal(err)
	}
	var metadata map[string]any
	for _, raw := range doc["nodes"].([]any) {
		node, _ := raw.(map[string]any)
		if node["id"] == "target" && node["type"] == "audio" {
			metadata, _ = node["metadata"].(map[string]any)
		}
	}
	key, _ := metadata["storageKey"].(string)
	if metadata["taskId"] != taskID || metadata["taskStatus"] != "succeeded" || !strings.HasPrefix(key, "resource:") {
		t.Fatalf("audio result not bound to target: taskMatch=%t status=%v hasResource=%t", metadata["taskId"] == taskID, metadata["taskStatus"], strings.HasPrefix(key, "resource:"))
	}
	var resource model.Resource
	if err := db.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), teamID, "audio", model.ResourceStatusReady).First(&resource).Error; err != nil {
		t.Fatalf("bound audio resource missing: %v", err)
	}
}

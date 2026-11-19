package team

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamMediaSkillQuoteAndSendFence(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	requests := make(chan string, 4)
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var input struct {
			Prompt string `json:"prompt"`
		}
		if json.NewDecoder(r.Body).Decode(&input) != nil {
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		requests <- input.Prompt
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"b64_json":"iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/a90AAAAASUVORK5CYII="}]}`))
	}))
	t.Cleanup(upstream.Close)
	members, db, group, owner := fixture(t)
	join := func(name, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, name, name, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	_, adminToken := join("media-admin", RoleAdmin)
	editor, token := join("media-editor", RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"imageModel": "fixture::image", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "test-only", "models": []string{"image"}, "modelProfiles": []any{map[string]any{"model": "image", "capability": "image", "protocol": "openai-image"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	skill := installStoryboardFixtureSkill(t, local.SkillsDomain(), "fixture-author", "合成媒体技能", false)
	generator := NewGeneration(db, local, local.TaskService())
	local.SetTeamMediaSkillSendPort(generator)
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	for _, canvasID := range []string{"media-skill-blocked", "media-skill-allowed", "media-skill-batch"} {
		doc := map[string]any{"id": canvasID, "revision": 0, "title": "合成画布", "nodes": []any{map[string]any{"id": "image", "type": "image", "title": "测试", "position": map[string]any{"x": 0, "y": 0}, "metadata": map[string]any{"model": "fixture::image", "prompt": "@[skill:" + skill.SkillID + "] 画一把红伞", "size": "1024x1024", "quality": "standard", "count": "1"}}}, "connections": []any{}}
		raw, _ := json.Marshal(doc)
		if _, err := workspace.CreateCanvas(token, raw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := points.New(db).SaveImageRates(0, []points.ImageRate{{ModelKey: "fixture::image", Size: "1024x1024", Quality: "standard", PointsPerImage: 8, APICostMicros: 400000}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "media-skill-fund", 100, ""); err != nil {
		t.Fatal(err)
	}
	if _, err := generator.Quote(token, "media-skill-blocked", "image"); err == nil {
		t.Fatal("ungranted skill was accepted")
	}
	mutation := TeamSkillMutation{MemberID: editor.ID, SkillID: skill.SkillID, VersionID: skill.VersionID, ContentHash: skill.ContentHash}
	grant, err := generator.GrantTeamSkill(adminToken, mutation)
	if err != nil {
		t.Fatal(err)
	}
	quote, err := generator.Quote(token, "media-skill-blocked", "image")
	if err != nil || quote.PromptFingerprint == "" || !strings.Contains(quote.EffectivePrompt, "合成技能正文") || strings.Contains(quote.EffectivePrompt, "UNSAFE_SCRIPT_CONTENT") {
		t.Fatalf("skill quote: %+v %v", quote, err)
	}
	request := GenerationRequest{OperationID: "media-skill-original", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, PromptFingerprint: quote.PromptFingerprint}
	if err := generator.RevokeTeamSkill(adminToken, editor.ID, skill.SkillID, grant.Revision); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.Submit(token, request); err == nil {
		t.Fatal("revoked quote was accepted")
	}
	var count int64
	if err := db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("revoked quote created a charge: %d %v", count, err)
	}
	var grantRow model.TeamSkillGrant
	if err := db.Where("team_id = ? AND member_id = ? AND skill_id = ?", group.ID, editor.ID, skill.SkillID).First(&grantRow).Error; err != nil {
		t.Fatal(err)
	}
	mutation.ExpectedRevision = grantRow.Revision
	grant, err = generator.GrantTeamSkill(adminToken, mutation)
	if err != nil {
		t.Fatal(err)
	}
	quote, err = generator.Quote(token, "media-skill-blocked", "image")
	if err != nil {
		t.Fatal(err)
	}
	request.CanvasRevision, request.ConfigRevision, request.RateRevision, request.PromptFingerprint = quote.CanvasRevision, quote.ConfigRevision, quote.Pricing.RateRevision, quote.PromptFingerprint
	charge, replayed, err := generator.Submit(token, request)
	if err != nil || replayed || charge.MediaSkillProofHash != quote.PromptFingerprint {
		t.Fatalf("skill submit: %+v %v", charge, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input struct {
		Prompt string                       `json:"prompt"`
		Skill  *model.TeamMediaSkillContext `json:"teamSkillContext"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Skill == nil || input.Prompt != quote.EffectivePrompt {
		t.Fatalf("frozen input: %+v %v", input, err)
	}
	if err := generator.ValidateTeamMediaSkillSendTx(context.Background(), db, charge, input.Skill); err == nil {
		t.Fatal("send validation accepted a nontransactional database")
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return generator.ValidateTeamMediaSkillSendTx(context.Background(), tx, charge, input.Skill)
	}); err != nil {
		t.Fatalf("authorized send rejected: %v", err)
	}
	rollback := errors.New("rollback synthetic authorization change")
	for _, tc := range []struct {
		name   string
		change func(*gorm.DB) error
	}{
		{"member role", func(tx *gorm.DB) error {
			return tx.Model(&model.TeamMember{}).Where("id = ?", editor.ID).UpdateColumn("role", RoleAdmin).Error
		}},
		{"grant revision", func(tx *gorm.DB) error {
			return tx.Table("team_skill_grants").Where("team_id = ? AND member_id = ? AND skill_id = ?", group.ID, editor.ID, skill.SkillID).UpdateColumn("revision", gorm.Expr("revision + 1")).Error
		}},
		{"skill version", func(tx *gorm.DB) error {
			return tx.Model(&model.SkillVersion{}).Where("id = ?", skill.VersionID).UpdateColumn("content_hash", strings.Repeat("c", 64)).Error
		}},
		{"skill file", func(tx *gorm.DB) error {
			return tx.Model(&model.SkillFile{}).Where("skill_version_id = ? AND path = ?", skill.VersionID, "SKILL.md").UpdateColumn("sha256", strings.Repeat("d", 64)).Error
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			err := db.Transaction(func(tx *gorm.DB) error {
				if err := tc.change(tx); err != nil {
					return err
				}
				if err := generator.ValidateTeamMediaSkillSendTx(context.Background(), tx, charge, input.Skill); !errors.Is(err, ErrGenerationChanged) {
					t.Fatalf("%s change was accepted: %v", tc.name, err)
				}
				return rollback
			})
			if !errors.Is(err, rollback) {
				t.Fatalf("synthetic change did not roll back: %v", err)
			}
		})
	}
	altered := *input.Skill
	altered.EffectivePrompt += " replaced"
	if err := db.Transaction(func(tx *gorm.DB) error {
		return generator.ValidateTeamMediaSkillSendTx(context.Background(), tx, charge, &altered)
	}); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("altered effective prompt accepted: %v", err)
	}
	if err := generator.RevokeTeamSkill(adminToken, editor.ID, skill.SkillID, grant.Revision); err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return generator.ValidateTeamMediaSkillSendTx(context.Background(), tx, charge, input.Skill)
	}); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("revoked send accepted: %v", err)
	}
	original, replayed, err := generator.Submit(token, request)
	if err != nil || !replayed || original.ID != charge.ID {
		t.Fatalf("original operation replay: %+v %v", original, err)
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	deadline := time.Now().Add(15 * time.Second)
	for time.Now().Before(deadline) {
		if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		if task.Status != model.TaskStatusQueued && task.Status != model.TaskStatusRunning {
			break
		}
		time.Sleep(100 * time.Millisecond)
	}
	if task.Status == model.TaskStatusQueued || task.Status == model.TaskStatusRunning || calls.Load() != 0 {
		t.Fatalf("revoked task reached upstream or never stopped: status=%s calls=%d error=%s", task.Status, calls.Load(), task.Error)
	}
	if task.FailureDiagnostics == nil || len(task.FailureDiagnostics.Requests) != 1 || task.FailureDiagnostics.Requests[0].Dispatched || task.FailureDiagnostics.Requests[0].Summary != ErrGenerationChanged.Error() {
		t.Fatalf("revoked task did not reach the authorization fence: %+v", task.FailureDiagnostics)
	}
	grantRow = model.TeamSkillGrant{}
	if err := db.Where("team_id = ? AND member_id = ? AND skill_id = ?", group.ID, editor.ID, skill.SkillID).First(&grantRow).Error; err != nil {
		t.Fatal(err)
	}
	mutation.ExpectedRevision = grantRow.Revision
	grant, err = generator.GrantTeamSkill(adminToken, mutation)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		return generator.ValidateTeamMediaSkillSendTx(context.Background(), tx, charge, input.Skill)
	}); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("a new grant revived the old frozen authorization: %v", err)
	}
	allowed, err := generator.Quote(token, "media-skill-allowed", "image")
	if err != nil {
		t.Fatal(err)
	}
	allowedRequest := GenerationRequest{OperationID: "media-skill-allowed", CanvasID: allowed.CanvasID, NodeID: allowed.NodeID, CanvasRevision: allowed.CanvasRevision, ConfigRevision: allowed.ConfigRevision, RateRevision: allowed.Pricing.RateRevision, PromptFingerprint: allowed.PromptFingerprint}
	allowedCharge, _, err := generator.Submit(token, allowedRequest)
	if err != nil {
		t.Fatal(err)
	}
	select {
	case sent := <-requests:
		if sent != allowed.EffectivePrompt || !strings.Contains(sent, "合成技能正文") {
			t.Fatalf("upstream prompt differs from confirmed prompt: %q", sent)
		}
	case <-time.After(5 * time.Second):
		var allowedTask model.Task
		if err := db.First(&allowedTask, "id = ?", allowedCharge.TaskID).Error; err != nil {
			t.Fatal(err)
		}
		var submissions []model.ImageSubmission
		if err := db.Where("task_id IN ?", []string{charge.TaskID, allowedCharge.TaskID}).Find(&submissions).Error; err != nil {
			t.Fatal(err)
		}
		for _, row := range submissions {
			t.Logf("submission %s: sends=%d accepted=%t state=%q", row.TaskID, row.SendCount, row.ResponseAccepted, row.TeamSendState)
		}
		t.Fatalf("authorized task did not reach upstream: status=%s stage=%s error=%s diagnostics=%+v", allowedTask.Status, allowedTask.Stage, allowedTask.Error, allowedTask.FailureDiagnostics)
	}

	items := []GenerationBatchItem{{NodeID: "image", Count: 2}}
	batchQuote, err := generator.QuoteBatch(token, "media-skill-batch", items)
	if err != nil || len(batchQuote.Items) != 1 || batchQuote.Items[0].Quote.PromptFingerprint == "" {
		t.Fatalf("skill batch quote: %+v %v", batchQuote, err)
	}
	batchItem := batchQuote.Items[0].Quote
	batchRequest := GenerationBatchRequest{OperationID: "media-skill-batch", CanvasID: batchQuote.CanvasID, CanvasRevision: batchQuote.CanvasRevision, Items: []GenerationBatchItem{{NodeID: "image", Count: 2, ConfigRevision: batchItem.ConfigRevision, RateRevision: batchItem.Pricing.RateRevision, PromptFingerprint: batchItem.PromptFingerprint}}}
	if err := generator.RevokeTeamSkill(adminToken, editor.ID, skill.SkillID, grant.Revision); err != nil {
		t.Fatal(err)
	}
	if _, err := generator.SubmitBatch(token, batchRequest); err == nil {
		t.Fatal("revoked skill batch quote was accepted")
	}
	grantRow = model.TeamSkillGrant{}
	if err := db.Where("team_id = ? AND member_id = ? AND skill_id = ?", group.ID, editor.ID, skill.SkillID).First(&grantRow).Error; err != nil {
		t.Fatal(err)
	}
	mutation.ExpectedRevision = grantRow.Revision
	if _, err := generator.GrantTeamSkill(adminToken, mutation); err != nil {
		t.Fatal(err)
	}
	batchQuote, err = generator.QuoteBatch(token, "media-skill-batch", items)
	if err != nil {
		t.Fatal(err)
	}
	batchItem = batchQuote.Items[0].Quote
	batchRequest.CanvasRevision = batchQuote.CanvasRevision
	batchRequest.Items[0].ConfigRevision, batchRequest.Items[0].RateRevision, batchRequest.Items[0].PromptFingerprint = batchItem.ConfigRevision, batchItem.Pricing.RateRevision, batchItem.PromptFingerprint
	batch, err := generator.SubmitBatch(token, batchRequest)
	if err != nil || len(batch.Charges) != 2 || batch.Replayed {
		t.Fatalf("skill batch submit: %+v %v", batch, err)
	}
	for _, child := range batch.Charges {
		if child.MediaSkillProofHash != batchItem.PromptFingerprint {
			t.Fatal("batch child lost its skill proof")
		}
		select {
		case sent := <-requests:
			if sent != batchItem.EffectivePrompt {
				t.Fatal("batch sent a different skill prompt")
			}
		case <-time.After(5 * time.Second):
			t.Fatal("authorized batch did not reach the upstream")
		}
	}
	replayedBatch, err := generator.SubmitBatch(token, batchRequest)
	if err != nil || !replayedBatch.Replayed || len(replayedBatch.Charges) != 2 || replayedBatch.Charges[0].ID != batch.Charges[0].ID || replayedBatch.Charges[1].ID != batch.Charges[1].ID {
		t.Fatalf("batch did not replay original charges: %+v %v", replayedBatch, err)
	}
}

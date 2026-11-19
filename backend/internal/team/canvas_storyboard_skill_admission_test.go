package team

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"
)

func TestStoryboardSkillRevokedBeforeSendStopsSyntheticWorker(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	fake := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		calls.Add(1)
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"choices":[{"message":{"content":"fixture"}}]}`))
	}))
	t.Cleanup(fake.Close)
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
	_, admin := join("revoke-admin", RoleAdmin)
	member, token := join("revoke-editor", RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": fake.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	skill := installStoryboardFixtureSkill(t, local.SkillsDomain(), group.ID, "撤权技能", true)
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	if _, err := generator.GrantTeamSkill(admin, TeamSkillMutation{MemberID: member.ID, SkillID: skill.SkillID, VersionID: skill.VersionID, ContentHash: skill.ContentHash}); err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	doc, _ := json.Marshal(map[string]any{"id": "revoke-canvas", "revision": 0, "title": "fixture", "nodes": []any{map[string]any{"id": "script", "type": "script", "metadata": map[string]any{"model": "fixture::model", "prompt": "剧情 @[skill:" + skill.SkillID + "]", "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}}}}, map[string]any{"id": "style", "type": "text", "title": "画风", "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "动画"}}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(token, doc); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "revoke-fund", 20, ""); err != nil {
		t.Fatal(err)
	}
	quote, err := generator.QuoteStoryboard(token, "revoke-canvas", "script", "fixture::model", 100)
	if err != nil {
		t.Fatal(err)
	}
	request := storyboardSkillRequest("revoke-before-send", quote)
	receipt, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || replay {
		t.Fatalf("submit: %+v %t %v", receipt, replay, err)
	}
	if err := generator.RevokeTeamSkill(admin, member.ID, skill.SkillID, 1); err != nil {
		t.Fatal(err)
	}
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	status := waitStoryboardStatus(t, generator, token, request.OperationID)
	var submission model.TeamTextSubmission
	if err := db.Where("task_id = ?", receipt.TaskID).First(&submission).Error; err != nil {
		t.Fatal(err)
	}
	if calls.Load() != 0 || status.TaskStatus != model.TaskStatusFailed || submission.State == model.TeamTextSending || submission.State == model.TeamTextUnknown || submission.State == model.TeamTextReceived {
		t.Fatalf("revoked request: status=%+v submission=%s calls=%d", status, submission.State, calls.Load())
	}
	again, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || !replay || again.TaskID != receipt.TaskID || calls.Load() != 0 {
		t.Fatalf("replay: %+v %t %v calls=%d", again, replay, err, calls.Load())
	}
	var count int64
	if err := db.Model(&model.Task{}).Where("user_id = ?", group.ID).Count(&count).Error; err != nil || count != 1 {
		t.Fatalf("tasks=%d err=%v", count, err)
	}
}

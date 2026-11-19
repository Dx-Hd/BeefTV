package team

import (
	"archive/zip"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"mime/multipart"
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
	"infinite-canvas/backend/internal/skills"
)

func installStoryboardFixtureSkill(t *testing.T, service *skills.Service, owner, name string, private bool) *skills.SkillItem {
	t.Helper()
	var archive bytes.Buffer
	writer := zip.NewWriter(&archive)
	for filename, text := range map[string]string{
		"SKILL.md":            "# 合成技能正文\n必须先读取 references/story.md\n读取 scripts/secret.py",
		"references/story.md": "合成技能参考内容",
		"scripts/secret.py":   "UNSAFE_SCRIPT_CONTENT",
		"assets/hidden.txt":   "UNUSED_ASSET_CONTENT",
	} {
		file, err := writer.Create(filename)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := io.WriteString(file, text); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	var body bytes.Buffer
	form := multipart.NewWriter(&body)
	file, err := form.CreateFormFile("file", "fixture.zip")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.Write(archive.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := form.Close(); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/fixture", &body)
	request.Header.Set("Content-Type", form.FormDataContentType())
	if err := request.ParseMultipartForm(20 << 20); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = request.MultipartForm.RemoveAll() })
	item, err := service.InstallSkillUpload(owner, "zip", request.MultipartForm.File["file"][0], skills.SkillInstallRequest{Name: name, IsPrivate: private})
	if err != nil {
		t.Fatal(err)
	}
	return item
}

func storyboardSkillRequest(operation string, quote StoryboardGenerationQuote) StoryboardGenerationRequest {
	return StoryboardGenerationRequest{OperationID: operation, CanvasID: quote.CanvasID, NodeID: quote.NodeID, ModelKey: quote.Pricing.ModelKey, CanvasRevision: quote.CanvasRevision, ContextHash: quote.ContextHash, RowsHash: quote.RowsHash, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: quote.Pricing.MaxOutputTokens, ConfirmedPoints: quote.Pricing.Points, Confirmation: quote.Confirmation, Confirmed: true}
}

func TestTeamStoryboardSkillAuthorizationFreezeAndRecovery(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	var calls atomic.Int32
	var unknown atomic.Bool
	var hold atomic.Bool
	entered, release := make(chan struct{}, 1), make(chan struct{})
	fake := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		calls.Add(1)
		var body struct {
			Messages []struct {
				Content string `json:"content"`
			} `json:"messages"`
		}
		if json.NewDecoder(r.Body).Decode(&body) != nil || len(body.Messages) != 1 {
			t.Error("invalid model request")
		} else {
			prompt := body.Messages[0].Content
			if !strings.Contains(prompt, "合成技能正文") || !strings.Contains(prompt, "合成技能参考内容") || strings.Contains(prompt, "UNSAFE_SCRIPT_CONTENT") || strings.Contains(prompt, "UNUSED_ASSET_CONTENT") {
				t.Errorf("skill context did not preserve the allowed files")
			}
		}
		if hold.Load() {
			entered <- struct{}{}
			<-release
		}
		w.Header().Set("Content-Type", "application/json")
		if unknown.Load() {
			_, _ = w.Write([]byte(`{"unexpected":true}`))
			return
		}
		result := `{"title":"测试","rows":[{"durationSeconds":5,"plotDescription":"合成镜头"}]}`
		_ = json.NewEncoder(w).Encode(map[string]any{"choices": []any{map[string]any{"message": map[string]any{"content": result}}}})
	}))
	t.Cleanup(fake.Close)
	members, db, group, owner := fixture(t)
	join := func(teamID, login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, login, login, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	admin, adminToken := join(group.ID, "skill-admin", RoleAdmin)
	editor, token := join(group.ID, "skill-editor", RoleEditor)
	other, otherToken := join(group.ID, "skill-other", RoleEditor)
	viewer, viewerToken := join(group.ID, "skill-viewer", RoleViewer)
	foreignTeam, err := members.Create(owner.WorkspaceID, "其他合成团队")
	if err != nil {
		t.Fatal(err)
	}
	foreign, foreignToken := join(foreignTeam.ID, "skill-foreign", RoleEditor)
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{"id": "fixture", "enabled": true, "baseUrl": fake.URL, "apiKey": "fixture-key", "apiFormat": "openai", "models": []string{"model"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}}}}})
	if err := local.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	public := installStoryboardFixtureSkill(t, local.SkillsDomain(), "fixture-author", "合成公开技能", false)
	own := installStoryboardFixtureSkill(t, local.SkillsDomain(), group.ID, "团队私有技能", true)
	foreignSkill := installStoryboardFixtureSkill(t, local.SkillsDomain(), foreignTeam.ID, "外国私有技能", true)
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(local.TeamTextDomainBinder())
	local.SetStoryboardSkillSendPort(generator)
	candidates, err := generator.TeamSkillCandidates(adminToken)
	if err != nil {
		t.Fatal(err)
	}
	seen := map[string]bool{}
	for _, item := range candidates {
		seen[item.SkillID] = true
	}
	if !seen[public.SkillID] || !seen[own.SkillID] || seen[foreignSkill.SkillID] {
		t.Fatalf("candidate isolation: %+v", candidates)
	}
	if _, err := generator.TeamSkillCandidates(token); !errors.Is(err, ErrForbidden) {
		t.Fatalf("editor candidate list: %v", err)
	}
	if list, err := generator.TeamSkillCatalog(token); err != nil || len(list) != 0 {
		t.Fatalf("initial catalog: %+v %v", list, err)
	}
	mutation := TeamSkillMutation{MemberID: editor.ID, SkillID: public.SkillID, VersionID: public.VersionID, ContentHash: public.ContentHash}
	if _, err := generator.GrantTeamSkill(token, mutation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("editor grant: %v", err)
	}
	foreignMutation := TeamSkillMutation{MemberID: editor.ID, SkillID: foreignSkill.SkillID, VersionID: foreignSkill.VersionID, ContentHash: foreignSkill.ContentHash}
	if _, err := generator.GrantTeamSkill(adminToken, foreignMutation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("foreign private grant: %v", err)
	}
	foreignMutation = mutation
	foreignMutation.MemberID = foreign.ID
	if _, err := generator.GrantTeamSkill(adminToken, foreignMutation); !errors.Is(err, ErrForbidden) {
		t.Fatalf("foreign member grant: %v", err)
	}
	wrong := mutation
	wrong.ContentHash = strings.Repeat("a", 64)
	if _, err := generator.GrantTeamSkill(adminToken, wrong); err == nil {
		t.Fatal("wrong version hash accepted")
	}
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	doc, _ := json.Marshal(map[string]any{"id": "skill-canvas", "revision": 0, "title": "合成画布", "nodes": []any{map[string]any{"id": "script", "type": "script", "metadata": map[string]any{"model": "fixture::model", "prompt": "合成剧情 @[skill:" + public.SkillID + "]", "storyboardShotCount": "1", "storyboardShotDuration": "5", "storyboard": map[string]any{"rows": []any{}}}}, map[string]any{"id": "style", "type": "text", "title": "画风", "metadata": map[string]any{"workflowKind": "styleboard", "stylePresetId": "animation", "content": "动画"}}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(token, doc); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := members.GrantPoints(group.ID, owner, "skill-fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	quote := func(as string) (StoryboardGenerationQuote, error) {
		return generator.QuoteStoryboard(as, "skill-canvas", "script", "fixture::model", 100)
	}
	if _, err := quote(token); err == nil {
		t.Fatal("ungranted skill quoted")
	}
	grant, err := generator.GrantTeamSkill(adminToken, mutation)
	if err != nil || !grant.Active || grant.Revision != 1 {
		t.Fatalf("grant: %+v %v", grant, err)
	}
	viewerMutation := mutation
	viewerMutation.MemberID = viewer.ID
	if _, err := generator.GrantTeamSkill(adminToken, viewerMutation); err != nil {
		t.Fatal(err)
	}
	if list, err := generator.TeamSkillCatalog(viewerToken); err != nil || len(list) != 1 || list[0].SkillID != public.SkillID {
		t.Fatalf("viewer authorized catalog: %+v %v", list, err)
	}
	privateMutation := TeamSkillMutation{MemberID: other.ID, SkillID: own.SkillID, VersionID: own.VersionID, ContentHash: own.ContentHash}
	if _, err := generator.GrantTeamSkill(adminToken, privateMutation); err != nil {
		t.Fatalf("team private grant: %v", err)
	}
	if err := db.Model(&model.Skill{}).Where("id = ?", own.SkillID).Update("owner_id", foreignTeam.ID).Error; err != nil {
		t.Fatal(err)
	}
	if items, err := generator.TeamMemberSkillGrants(adminToken, other.ID); err != nil || len(items) != 1 || items[0].Name != "" || items[0].Revision != 1 {
		t.Fatalf("foreign private grant metadata was not redacted: %+v %v", items, err)
	}
	if err := generator.RevokeTeamSkill(adminToken, other.ID, own.SkillID, 1); err != nil {
		t.Fatalf("revoke unavailable private skill: %v", err)
	}
	otherMutation := mutation
	otherMutation.MemberID = other.ID
	if _, err := generator.GrantTeamSkill(adminToken, otherMutation); err != nil {
		t.Fatal(err)
	}
	if err := generator.RevokeTeamSkill(adminToken, other.ID, public.SkillID, 1); err != nil {
		t.Fatal(err)
	}
	if _, err := quote(otherToken); err == nil {
		t.Fatal("revoked member quoted")
	}
	if _, err := quote(foreignToken); err == nil {
		t.Fatal("foreign team quoted")
	}
	if _, err := quote(viewerToken); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quoted: %v", err)
	}
	if list, err := generator.TeamSkillCatalog(token); err != nil || len(list) != 1 || list[0].SkillID != public.SkillID {
		t.Fatalf("member catalog: %+v %v", list, err)
	}
	old, err := quote(token)
	if err != nil {
		t.Fatal(err)
	}
	oldRequest := storyboardSkillRequest("old-grant", old)
	if err := generator.RevokeTeamSkill(adminToken, editor.ID, public.SkillID, 1); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, oldRequest); err == nil {
		t.Fatal("revoked quote submitted")
	}
	mutation.ExpectedRevision = 2
	grant, err = generator.GrantTeamSkill(adminToken, mutation)
	if err != nil || grant.Revision != 3 {
		t.Fatalf("regrant: %+v %v", grant, err)
	}
	if _, err := generator.GrantTeamSkill(adminToken, mutation); err == nil {
		t.Fatal("stale grant revision accepted")
	}
	if _, _, err := generator.SubmitStoryboard(token, oldRequest); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("old quote after regrant: %v", err)
	}
	newQuote, err := quote(token)
	if err != nil || newQuote.ContextHash == old.ContextHash {
		t.Fatalf("regrant quote: %+v %v", newQuote, err)
	}
	if err := members.UpdateMember(group.ID, editor.ID, Principal{MemberID: admin.ID}, RoleAdmin, nil); err != nil {
		t.Fatal(err)
	}
	if err := members.UpdateMember(group.ID, editor.ID, Principal{MemberID: admin.ID}, RoleEditor, nil); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, storyboardSkillRequest("role-changed", newQuote)); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed role accepted: %v", err)
	}
	newQuote, err = quote(token)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Skill{}).Where("id = ?", public.SkillID).Update("current_version_id", "changed-version").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, storyboardSkillRequest("changed-version", newQuote)); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed current version accepted: %v", err)
	}
	if err := db.Model(&model.Skill{}).Where("id = ?", public.SkillID).Update("current_version_id", public.VersionID).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, storyboardSkillRequest("restored-version", newQuote)); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("restored current version accepted an old quote: %v", err)
	}
	newQuote, err = quote(token)
	if err != nil {
		t.Fatal(err)
	}
	var entry model.SkillFile
	if err := db.Where("skill_version_id = ? AND path = ?", public.VersionID, "references/story.md").First(&entry).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.SkillFile{}).Where("id = ?", entry.ID).Update("sha256", strings.Repeat("a", 64)).Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitStoryboard(token, storyboardSkillRequest("changed-file", newQuote)); err == nil {
		t.Fatal("changed reference file accepted")
	}
	if err := db.Model(&model.SkillFile{}).Where("id = ?", entry.ID).Update("sha256", entry.SHA256).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.SkillVersion{}).Where("id = ?", public.VersionID).Update("market_release_json", `{"skillId":"fixture","releaseId":"fixture","requirements":["model.image"]}`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := quote(token); err == nil {
		t.Fatal("unsupported skill capability accepted")
	}
	if err := db.Model(&model.SkillVersion{}).Where("id = ?", public.VersionID).Update("market_release_json", "").Error; err != nil {
		t.Fatal(err)
	}
	newQuote, err = quote(token)
	if err != nil {
		t.Fatal(err)
	}
	request := storyboardSkillRequest("skill-success", newQuote)
	receipt, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || replay {
		t.Fatalf("submit: %+v %t %v", receipt, replay, err)
	}
	hold.Store(true)
	local.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = local.StopWorker(ctx)
	})
	select {
	case <-entered:
	case <-time.After(15 * time.Second):
		close(release)
		t.Fatal("storyboard did not reach the synthetic upstream")
	}
	if err := generator.RevokeTeamSkill(adminToken, editor.ID, public.SkillID, 3); err != nil {
		close(release)
		t.Fatal(err)
	}
	hold.Store(false)
	close(release)
	status := waitStoryboardStatus(t, generator, token, request.OperationID)
	if !status.ResultAvailable || status.Receipt.Status != "settled" || calls.Load() != 1 {
		t.Fatalf("result: %+v calls=%d", status, calls.Load())
	}
	if _, _, err := generator.ApplyStoryboard(token, request.OperationID, newQuote.CanvasRevision); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("revoked apply: %v", err)
	}
	original, err := generator.StoryboardByOperation(token, request.OperationID)
	if err != nil || !original.ResultAvailable || !strings.Contains(original.ResultText, "合成镜头") {
		t.Fatalf("recover original: %+v %v", original, err)
	}
	receipt2, replay, err := generator.SubmitStoryboard(token, request)
	if err != nil || !replay || receipt2.TaskID != receipt.TaskID || calls.Load() != 1 {
		t.Fatalf("replay after revocation: %+v %t %v", receipt2, replay, err)
	}
	mutation.ExpectedRevision = 4
	if _, err := generator.GrantTeamSkill(adminToken, mutation); err != nil {
		t.Fatal(err)
	}
	unknown.Store(true)
	unknownQuote, err := quote(token)
	if err != nil {
		t.Fatal(err)
	}
	unknownRequest := storyboardSkillRequest("skill-unknown", unknownQuote)
	unknownReceipt, _, err := generator.SubmitStoryboard(token, unknownRequest)
	if err != nil {
		t.Fatal(err)
	}
	unknownStatus := waitStoryboardStatus(t, generator, token, unknownRequest.OperationID)
	if unknownStatus.RecoveryState != model.TeamTextUnknown || unknownStatus.Receipt.Status != "reserved" || calls.Load() != 2 {
		t.Fatalf("unknown state: %+v calls=%d", unknownStatus, calls.Load())
	}
	again, replay, err := generator.SubmitStoryboard(token, unknownRequest)
	if err != nil || !replay || again.TaskID != unknownReceipt.TaskID || calls.Load() != 2 {
		t.Fatalf("unknown replay: %+v %t %v", again, replay, err)
	}
	unknownRequest.OperationID = "skill-unknown-new"
	if _, _, err := generator.SubmitStoryboard(token, unknownRequest); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("new send after unknown: %v", err)
	}
	account, err := members.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 16 {
		t.Fatalf("unexpected balance: %+v %v", account, err)
	}
}

package team

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamTextReferenceResolution(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, invitation, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, _, err := service.Join(invitation, "reference-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	for _, asset := range []struct{ user, raw string }{
		{group.ID, `{"id":"owned","kind":"text","title":"fixture","coverUrl":"","tags":[],"data":{"content":"真实素材"}}`},
		{"another-team", `{"id":"foreign","kind":"text","title":"fixture","coverUrl":"","tags":[],"data":{"content":"不可读取"}}`},
	} {
		if _, err := local.CanvasService().UpsertUserAsset(asset.user, json.RawMessage(asset.raw)); err != nil {
			t.Fatal(err)
		}
	}
	if err := db.Create(&model.Asset{ID: "picture", UserID: group.ID, Kind: "image", Title: "fixture", PayloadJSON: `{}`}).Error; err != nil {
		t.Fatal(err)
	}
	var doc textGenerationDocument
	if err := json.Unmarshal([]byte(`{"revision":1,"nodes":[{"id":"one","type":"text","metadata":{"content":"一"}},{"id":"two","type":"text","metadata":{"content":"二"}},{"id":"bound","type":"text","metadata":{"assetId":"owned","content":"伪造"}},{"id":"target","type":"text","metadata":{}}],"connections":[{"fromNodeId":"one","toNodeId":"target"},{"fromNodeId":"two","toNodeId":"target"}]}`), &doc); err != nil {
		t.Fatal(err)
	}
	cases := []struct {
		prompt, want string
		denied       bool
	}{
		{"写作", "写作\n\n一\n\n二", false},
		{"先 @[node:two]，再 @[node:one] 和 @[node:two]", "先 【文本1】，再 【文本2】 和 【文本1】\n\n【文本1】\n二\n\n【文本2】\n一", false},
		{"读取 @[asset:owned]", "读取 【文本1】\n\n【文本1】\n真实素材", false},
		{"读取 @文本2", "读取 【文本1】\n\n【文本1】\n二", false},
		{"@[asset:foreign]", "", true},
		{"@[asset:picture]", "", true},
		{"@[node:bound]", "", true},
		{"@[asset:owned] @[asset:]", "", true},
		{"@[skill:skill]", "", true},
		{"@图片1", "", true},
	}
	for _, tc := range cases {
		t.Run(tc.prompt, func(t *testing.T) {
			err := db.Transaction(func(tx *gorm.DB) error {
				got, _, err := resolveTextGenerationReferences(tx, local.BindDomain(tx), member, doc, "", "target", tc.prompt)
				if tc.denied {
					if err == nil {
						t.Errorf("unsupported reference accepted")
					}
				} else if err != nil || got != tc.want {
					t.Errorf("got %q, want %q: %v", got, tc.want, err)
				}
				return nil
			})
			if err != nil {
				t.Fatal(err)
			}
		})
	}
	doc.Connections[0].FromNodeID = "bound"
	if err := db.Transaction(func(tx *gorm.DB) error {
		_, _, err := resolveTextGenerationReferences(tx, local.BindDomain(tx), member, doc, "", "target", "写作")
		if err == nil {
			t.Error("forged asset-bound node accepted")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}

func TestTeamTextReferenceQuoteAdmissionAndCancellation(t *testing.T) {
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		t.Error("unexpected model request")
		w.WriteHeader(http.StatusInternalServerError)
	}))
	defer server.Close()
	service, db, group, owner := fixture(t)
	_, invite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invite, "references", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	_, viewInvite, err := service.Invite(group.ID, owner, RoleViewer, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, viewer, err := service.Join(viewInvite, "viewer", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	local := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = local.Close() })
	workspace := NewCanvasWorkspace(db, local.CanvasService(), local.ResourceService(), local)
	asset := json.RawMessage(`{"id":"text-asset","kind":"text","title":"fixture","coverUrl":"","tags":[],"data":{"content":"素材原文"}}`)
	if _, err := workspace.CreateAsset(token, asset); err != nil {
		t.Fatal(err)
	}
	document := json.RawMessage(`{"id":"text-canvas","revision":0,"title":"fixture","nodes":[{"id":"source","type":"text","metadata":{"content":"画布原文"}},{"id":"target","type":"text","metadata":{"model":"fixture::model","prompt":"结合 @[node:source] 和 @[asset:text-asset]"}}],"connections":[{"id":"edge","fromNodeId":"source","toNodeId":"target"}]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 100}}, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(group.ID, owner, "fund", 30, ""); err != nil {
		t.Fatal(err)
	}
	binder := teamTextTestBinder{base: local, config: generation.Config{APIFormat: "openai", InterfaceType: "chat-completion", BaseURL: server.URL, APIKey: "fixture", Model: "model", Count: "1"}}
	generator := NewGeneration(db, local, local.TaskService()).WithTextBinder(binder)
	if _, err := generator.QuoteText(viewer, "text-canvas", "target", 100); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer quote: %v", err)
	}
	quote, err := generator.QuoteText(token, "text-canvas", "target", 100)
	want := "结合 【文本1】 和 【文本2】\n\n【文本1】\n画布原文\n\n【文本2】\n素材原文"
	if err != nil || quote.EffectivePrompt != want || len(quote.ReferenceFingerprint) != 64 {
		t.Fatalf("quote prompt=%q fingerprint=%q err=%v", quote.EffectivePrompt, quote.ReferenceFingerprint, err)
	}
	request := TextGenerationRequest{OperationID: "references", CanvasID: quote.CanvasID, NodeID: quote.NodeID, CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision, MaxOutputTokens: 100, ReferenceFingerprint: quote.ReferenceFingerprint}
	_, secondInvite, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, secondToken, err := service.Join(secondInvite, "second-editor", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitText(secondToken, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("another member accepted quote: %v", err)
	}
	if _, _, err := generator.SubmitText(viewer, request); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer submitted: %v", err)
	}
	missingFingerprint := request
	missingFingerprint.ReferenceFingerprint = ""
	if _, _, err := generator.SubmitText(token, missingFingerprint); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("missing fingerprint accepted: %v", err)
	}
	foreign, err := service.Create(owner.WorkspaceID, "foreign")
	if err != nil {
		t.Fatal(err)
	}
	_, foreignInvite, err := service.Invite(foreign.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, foreignToken, err := service.Join(foreignInvite, "foreign", "fixture", "fixture-password")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := generator.QuoteText(foreignToken, "text-canvas", "target", 100); err == nil {
		t.Fatal("foreign team quoted canvas")
	}
	current, err := workspace.Asset(token, "text-asset")
	if err != nil {
		t.Fatal(err)
	}
	var view struct {
		TeamRevision string `json:"teamRevision"`
	}
	if err := json.Unmarshal(current, &view); err != nil {
		t.Fatal(err)
	}
	changed := "已修改的素材"
	if _, err := workspace.EditAsset(token, "text-asset", view.TeamRevision, "fixture", &changed); err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed asset accepted: %v", err)
	}
	fresh, err := generator.QuoteText(token, "text-canvas", "target", 100)
	if err != nil || fresh.ReferenceFingerprint == quote.ReferenceFingerprint || !strings.Contains(fresh.EffectivePrompt, changed) {
		t.Fatalf("fresh quote: %v", err)
	}
	version := model.AssetVersion{ID: "text-version", AssetID: "text-asset", Version: 1, Status: model.AssetVersionStatusConfirmed, DefinitionJSON: `{"content":"fixture"}`}
	if err := db.Create(&version).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Asset{}).Where("id = ? AND user_id = ?", "text-asset", group.ID).Update("primary_version_id", version.ID).Error; err != nil {
		t.Fatal(err)
	}
	fresh, err = generator.QuoteText(token, "text-canvas", "target", 100)
	if err != nil {
		t.Fatal(err)
	}
	request.ReferenceFingerprint = fresh.ReferenceFingerprint
	if err := db.Model(&model.AssetVersion{}).Where("id = ?", version.ID).Update("note", "changed").Error; err != nil {
		t.Fatal(err)
	}
	if _, _, err := generator.SubmitText(token, request); !errors.Is(err, ErrGenerationChanged) {
		t.Fatalf("changed asset version accepted: %v", err)
	}
	accountBefore, err := service.PointAccount(group.ID, owner)
	if err != nil || accountBefore.Account.Balance != 30 {
		t.Fatalf("stale quote changed balance: %d %v", accountBefore.Account.Balance, err)
	}
	fresh, err = generator.QuoteText(token, "text-canvas", "target", 100)
	if err != nil {
		t.Fatal(err)
	}
	request.ReferenceFingerprint = fresh.ReferenceFingerprint
	charge, replay, err := generator.SubmitText(token, request)
	if err != nil || replay || charge.Status != "reserved" || charge.Points != 7 {
		t.Fatalf("submit: replay=%t charge=%s err=%v", replay, charge.Status, err)
	}
	var task model.Task
	if err := db.First(&task, "id = ?", charge.TaskID).Error; err != nil {
		t.Fatal(err)
	}
	var input generation.Input
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil || input.Prompt != fresh.EffectivePrompt {
		t.Fatalf("frozen prompt differs: %v", err)
	}
	status, err := generator.Cancel(context.Background(), token, charge.TaskID)
	if err != nil || status.Task != model.TaskStatusCancelled || status.Charge.Status != "refunded" {
		t.Fatalf("cancel: task=%s charge=%s err=%v", status.Task, status.Charge.Status, err)
	}
	account, err := service.PointAccount(group.ID, owner)
	if err != nil || account.Account.Balance != 30 {
		t.Fatalf("balance=%d err=%v", account.Account.Balance, err)
	}
}

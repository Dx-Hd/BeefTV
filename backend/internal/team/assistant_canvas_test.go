package team

import (
	"context"
	"encoding/json"
	"errors"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type assistantCanvasFixture struct {
	service     *Service
	workspace   *CanvasWorkspace
	owner       Principal
	teamID      string
	editorID    string
	editor      string
	otherEditor string
	viewer      string
	outsider    string
}

func newAssistantCanvasFixture(t *testing.T) assistantCanvasFixture {
	t.Helper()
	service, db, group, owner := fixture(t)
	if err := db.AutoMigrate(&model.TeamAssistantTurn{}, &model.TeamAssistantOperation{}, &model.TeamAssistantReceipt{}, &model.TeamAssistantModelProposal{}); err != nil {
		t.Fatal(err)
	}
	other, err := service.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, login, role string) (string, string) {
		t.Helper()
		_, invitation, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := service.Join(invitation, login, login, "synthetic-password")
		if err != nil {
			t.Fatal(err)
		}
		return member.ID, token
	}
	editorID, editor := join(group.ID, "editor", RoleEditor)
	_, otherEditor := join(group.ID, "editor-two", RoleEditor)
	_, viewer := join(group.ID, "viewer", RoleViewer)
	_, outsider := join(other.ID, "outsider", RoleEditor)
	canvasService := canvas.New(repository.New(db), nil)
	workspace := NewCanvasWorkspace(db, canvasService, nil, nil)
	for _, item := range []struct{ token, id, content string }{
		{editor, "asset-team", "团队素材"},
		{editor, "asset-unreferenced", "未引用素材"},
		{outsider, "asset-foreign", "其他团队素材"},
	} {
		raw, _ := json.Marshal(map[string]any{"id": item.id, "kind": "text", "title": item.id, "coverUrl": "", "data": map[string]any{"content": item.content}, "tags": []string{}})
		if _, err := workspace.CreateAsset(item.token, raw); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := canvasService.UpsertUserAsset("owner", json.RawMessage(`{"id":"asset-personal","kind":"text","title":"个人素材","coverUrl":"","data":{"content":"个人内容"},"tags":[]}`)); err != nil {
		t.Fatal(err)
	}
	const current = `{"id":"assistant-canvas","revision":0,"title":"团队画布","nodes":[{"id":"text-node","type":"text","title":"文字","position":{"x":20,"y":30},"width":300,"height":200,"metadata":{"content":"初始内容","assetId":"asset-team","apiKey":"synthetic-secret","resourceUrl":"https://example.invalid/image?token=synthetic-secret","largeNumber":9007199254740993}},{"id":"foreign-reference","type":"text","title":"外部引用","metadata":{"assetId":"asset-foreign"}},{"id":"personal-reference","type":"text","title":"个人引用","metadata":{"assetId":"asset-personal"}}],"connections":[]}`
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(current)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"same-team-canvas","revision":0,"title":"其他画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(outsider, json.RawMessage(`{"id":"foreign-canvas","revision":0,"title":"外部画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := canvasService.UpsertUserCanvasProject("owner", json.RawMessage(`{"id":"personal-canvas","revision":0,"title":"个人画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	return assistantCanvasFixture{service: service, workspace: workspace, owner: owner, teamID: group.ID, editorID: editorID, editor: editor, otherEditor: otherEditor, viewer: viewer, outsider: outsider}
}

func assistantExecute(t *testing.T, scope *AssistantCanvas, token, op string, params any) (json.RawMessage, error) {
	t.Helper()
	raw, err := json.Marshal(params)
	if err != nil {
		t.Fatal(err)
	}
	if assistantWriteOperation(op) {
		receipt, err := scope.ExecuteWrite(context.Background(), token, op, kernel.NewID(), raw)
		return receipt.Result, err
	}
	return scope.Execute(context.Background(), token, op, raw)
}

func requireAssistantReason(t *testing.T, err error, reason string) {
	t.Helper()
	var operationError *operations.Error
	if !errors.As(err, &operationError) || operationError.Reason != reason {
		t.Fatalf("expected %s, got %v", reason, err)
	}
}

func TestTeamAssistantCanvasScopeAndDescriptors(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"same-team-canvas", "foreign-canvas", "personal-canvas"} {
		_, err := assistantExecute(t, scope, f.editor, "canvas.get", map[string]any{"canvasId": id})
		requireAssistantReason(t, err, "team_canvas_scope_denied")
	}
	_, err = assistantExecute(t, scope, f.editor, "canvas.node.update", map[string]any{"canvasId": "same-team-canvas", "nodeId": "text-node", "expectedRevision": 1, "patch": map[string]any{"title": "不允许"}})
	requireAssistantReason(t, err, "team_canvas_scope_denied")
	for _, id := range []string{"foreign-canvas", "personal-canvas"} {
		if _, err := f.workspace.BindAssistantCanvas(ctx, f.editor, id, AssistantEdit); err == nil {
			t.Fatalf("bound foreign canvas %s", id)
		}
	}
	if _, err := assistantExecute(t, scope, f.otherEditor, "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("different member token: %v", err)
	}
	if _, err := assistantExecute(t, scope, f.outsider, "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other team token: %v", err)
	}
	if _, err := assistantExecute(t, scope, "invalid", "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); !errors.Is(err, ErrCredentials) {
		t.Fatalf("invalid session: %v", err)
	}
	descriptors, err := scope.Descriptors(ctx, f.editor)
	if err != nil {
		t.Fatal(err)
	}
	found := map[string]operations.Descriptor{}
	for _, item := range descriptors {
		found[item.ID] = item
	}
	if len(found) != 6 || found["canvas.get"].ID == "" || found["asset.get"].ID == "" || found["canvas.node.update"].ID == "" || found["canvas.nodes.create"].ID == "" || found["canvas.node.delete"].ID == "" || found["canvas.edge.create"].ID == "" {
		t.Fatalf("unexpected descriptors: %+v", descriptors)
	}
	if found["asset.get"].Scope != operations.ScopeCanvas || found["canvas.node.update"].Replay != "safe" {
		t.Fatalf("incorrect scope or replay policy: %+v", descriptors)
	}
	for _, id := range []string{"canvas.generation.propose", "canvas.generation.submit", "generation.estimate", "media.review", "canvas.document.commit", "canvas.search", "asset.list", "task.get"} {
		if _, ok := found[id]; ok {
			t.Fatalf("unsafe descriptor %s", id)
		}
		_, err := assistantExecute(t, scope, f.editor, id, map[string]any{"canvasId": "assistant-canvas"})
		requireAssistantReason(t, err, "team_operation_denied")
	}
	if err := (teamAssistantDescriptorScope{}).Allows(&operations.Op{ID: "canvas.get"}, json.RawMessage(`{}`)); err == nil {
		t.Fatal("personal operation registry must not execute this scope")
	}
	viewerScope, err := f.workspace.BindAssistantCanvas(ctx, f.viewer, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	viewerDescriptors, err := viewerScope.Descriptors(ctx, f.viewer)
	if err != nil {
		t.Fatal(err)
	}
	if len(viewerDescriptors) != 2 {
		t.Fatalf("viewer descriptors: %+v", viewerDescriptors)
	}
	for _, item := range viewerDescriptors {
		if !item.ReadOnly {
			t.Fatalf("viewer has write descriptor: %+v", item)
		}
	}
	_, err = assistantExecute(t, viewerScope, f.viewer, "canvas.node.update", map[string]any{"canvasId": "assistant-canvas", "nodeId": "text-node", "expectedRevision": 1, "patch": map[string]any{"content": "不允许"}})
	if !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer write: %v", err)
	}
}

func TestTeamAssistantCanvasAssetBoundaryAndRedaction(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	result, err := assistantExecute(t, scope, f.editor, "canvas.get", map[string]any{"canvasId": "assistant-canvas"})
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(result), "synthetic-secret") || !strings.Contains(string(result), "[redacted]") || !strings.Contains(string(result), "9007199254740993") {
		t.Fatalf("unsafe or lossy canvas result: %s", result)
	}
	asset, err := assistantExecute(t, scope, f.editor, "asset.get", map[string]any{"assetId": "asset-team"})
	if err != nil || !strings.Contains(string(asset), "团队素材") {
		t.Fatalf("referenced team asset: %s %v", asset, err)
	}
	_, err = assistantExecute(t, scope, f.editor, "asset.get", map[string]any{"assetId": "asset-unreferenced"})
	requireAssistantReason(t, err, "team_asset_scope_denied")
	for _, id := range []string{"asset-foreign", "asset-personal"} {
		_, err := assistantExecute(t, scope, f.editor, "asset.get", map[string]any{"assetId": id})
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			t.Fatalf("referenced asset from another owner %s: %v", id, err)
		}
	}
	_, err = assistantExecute(t, scope, f.editor, "asset.get", map[string]any{"assetId": "asset-team", "canvasId": "foreign-canvas"})
	requireAssistantReason(t, err, "invalid_params")
	if _, _, err := f.workspace.CommitCanvas(f.editor, "assistant-canvas", 1, json.RawMessage(`{"nodes":[]}`)); err != nil {
		t.Fatal(err)
	}
	_, err = assistantExecute(t, scope, f.editor, "asset.get", map[string]any{"assetId": "asset-team"})
	requireAssistantReason(t, err, "team_asset_scope_denied")
}

func TestTeamAssistantCanvasPreservesReservedTask(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	document := json.RawMessage(`{"id":"pending-canvas","revision":0,"title":"待结算画布","nodes":[{"id":"pending-node","type":"image","title":"生成节点","metadata":{"taskId":"synthetic-task","status":"loading"}}],"connections":[]}`)
	if _, err := f.workspace.CreateCanvas(f.editor, document); err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "synthetic-task", UserID: f.teamID, ProjectID: "pending-canvas", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1}
	charge := model.TeamGenerationCharge{ID: "synthetic-charge", TeamID: f.teamID, MemberID: f.editorID, OperationID: "synthetic-op", RequestHash: "fixture", CanvasID: "pending-canvas", NodeID: "pending-node", TaskID: task.ID, RouteRun: 1, Status: "reserved"}
	if err := f.workspace.db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "pending-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	result, err := assistantExecute(t, scope, f.editor, "canvas.node.update", map[string]any{"canvasId": "pending-canvas", "nodeId": "pending-node", "expectedRevision": 1, "patch": map[string]any{"title": "新标题"}})
	if err != nil || !strings.Contains(string(result), `"revision":2`) {
		t.Fatalf("update pending node: %s %v", result, err)
	}
	updated, err := f.workspace.Canvas(f.editor, "pending-canvas")
	if err != nil || !strings.Contains(string(updated), `"taskId":"synthetic-task"`) {
		t.Fatalf("task binding lost: %s %v", updated, err)
	}
	var current model.TeamGenerationCharge
	if err := f.workspace.db.First(&current, "id = ?", charge.ID).Error; err != nil || current.Status != "reserved" {
		t.Fatalf("charge changed: %v", err)
	}
	_, err = assistantExecute(t, scope, f.editor, "canvas.node.update", map[string]any{"canvasId": "pending-canvas", "nodeId": "pending-node", "expectedRevision": 2, "patch": map[string]any{"taskId": "other-task"}})
	requireAssistantReason(t, err, "invalid_params")
}

func TestTeamAssistantCanvasConcurrentEdits(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	first, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	second, err := f.workspace.BindAssistantCanvas(context.Background(), f.otherEditor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	start := make(chan struct{})
	results := make(chan error, 2)
	var group sync.WaitGroup
	for _, item := range []struct {
		scope          *AssistantCanvas
		token, content string
	}{
		{first, f.editor, "编辑一"}, {second, f.otherEditor, "编辑二"},
	} {
		group.Add(1)
		go func(item struct {
			scope          *AssistantCanvas
			token, content string
		}) {
			defer group.Done()
			<-start
			params, _ := json.Marshal(map[string]any{"canvasId": "assistant-canvas", "nodeId": "text-node", "expectedRevision": 1, "patch": map[string]any{"content": item.content}})
			_, err := item.scope.ExecuteWrite(context.Background(), item.token, "canvas.node.update", kernel.NewID(), params)
			results <- err
		}(item)
	}
	close(start)
	group.Wait()
	close(results)
	var succeeded, conflicted int
	for err := range results {
		if err == nil {
			succeeded++
			continue
		}
		var appError *kernel.AppError
		if errors.As(err, &appError) && appError.Status == 409 {
			conflicted++
			continue
		}
		t.Fatalf("unexpected concurrent error: %v", err)
	}
	if succeeded != 1 || conflicted != 1 {
		t.Fatalf("succeeded=%d conflicted=%d", succeeded, conflicted)
	}
	revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas")
	if err != nil || revision != 2 {
		t.Fatalf("revision=%d err=%v", revision, err)
	}
}

func TestTeamAssistantCanvasCASAndRevocation(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	for i := 0; i < 2; i++ {
		if _, err := assistantExecute(t, scope, f.editor, "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); err != nil {
			t.Fatal(err)
		}
	}
	params := map[string]any{"canvasId": "assistant-canvas", "nodeId": "text-node", "expectedRevision": 1, "patch": map[string]any{"content": "团队编辑"}}
	result, err := assistantExecute(t, scope, f.editor, "canvas.node.update", params)
	if err != nil || !strings.Contains(string(result), `"revision":2`) || !strings.Contains(string(result), "团队编辑") {
		t.Fatalf("update: %s %v", result, err)
	}
	if _, err := assistantExecute(t, scope, f.editor, "canvas.node.update", params); err == nil {
		t.Fatal("stale write succeeded")
	}
	document, err := f.workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || !strings.Contains(string(document), "团队编辑") || !strings.Contains(string(document), "9007199254740993") {
		t.Fatalf("lost data after CAS: %s %v", document, err)
	}
	for _, patch := range []map[string]any{{"taskId": "forged"}, {"pluginData": map[string]any{"x": 1}}, {"prompt": "one", "content": "two"}, {}} {
		params["expectedRevision"], params["patch"] = 2, patch
		if _, err := assistantExecute(t, scope, f.editor, "canvas.node.update", params); err == nil {
			t.Fatalf("invalid patch succeeded: %+v", patch)
		}
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	params["patch"] = map[string]any{"content": "降权后写入"}
	if _, err := assistantExecute(t, scope, f.editor, "canvas.node.update", params); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded member wrote: %v", err)
	}
	if _, err := assistantExecute(t, scope, f.editor, "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); err != nil {
		t.Fatalf("downgraded member cannot read: %v", err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := assistantExecute(t, scope, f.editor, "canvas.get", map[string]any{"canvasId": "assistant-canvas"}); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked member read: %v", err)
	}
}

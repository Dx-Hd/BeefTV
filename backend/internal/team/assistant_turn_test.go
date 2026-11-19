package team

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/database"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

func assistantWrite(t *testing.T, scope *AssistantCanvas, token, operation, operationID string, params any) (AssistantWriteReceipt, error) {
	t.Helper()
	raw, err := json.Marshal(params)
	if err != nil {
		t.Fatal(err)
	}
	return scope.ExecuteWrite(context.Background(), token, operation, operationID, raw)
}

func createdAssistantNode(t *testing.T, receipt AssistantWriteReceipt) string {
	t.Helper()
	var result struct {
		Created []struct {
			ID string `json:"id"`
		} `json:"created"`
	}
	if err := json.Unmarshal(receipt.Result, &result); err != nil || len(result.Created) != 1 || result.Created[0].ID == "" {
		t.Fatalf("missing created node: %s %v", receipt.Result, err)
	}
	return result.Created[0].ID
}

func TestTeamAssistantTurnRequiresRegisteredTables(t *testing.T) {
	service, db, group, owner := fixture(t)
	if err := db.Migrator().DropTable(&model.TeamAssistantTurn{}); err != nil {
		t.Fatal(err)
	}
	_, invitation, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invitation, "editor", "editor", "synthetic-password")
	if err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"unmigrated","revision":0,"title":"未注册","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.BindAssistantCanvas(context.Background(), token, "unmigrated", AssistantEdit); err == nil {
		t.Fatal("turn binding succeeded without assistant tables")
	}
}

func TestTeamAssistantTurnRecoveryAndReplay(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	params := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "新图", "type": "image"}}}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "", params); err == nil {
		t.Fatal("missing operation ID accepted")
	}
	raw, _ := json.Marshal(params)
	if _, err := scope.Execute(ctx, f.editor, "canvas.nodes.create", raw); operations.AsError(err).Reason != "operation_id_required" {
		t.Fatalf("write without receipt: %v", err)
	}
	first, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "stable-create", params)
	if err != nil || first.Replayed || first.ExpectedRevision != 1 || len(first.PayloadHash) != 64 {
		t.Fatalf("first write: %+v %v", first, err)
	}
	nodeID := createdAssistantNode(t, first)
	reordered := json.RawMessage(`{"nodes":[{"type":"image","title":"新图"}],"expectedRevision":1,"canvasId":"assistant-canvas"}`)
	canonical, err := scope.ExecuteWrite(ctx, f.editor, "canvas.nodes.create", "stable-create", reordered)
	if err != nil || !canonical.Replayed || canonical.PayloadHash != first.PayloadHash {
		t.Fatalf("canonical payload replay: %+v %v", canonical, err)
	}
	ambiguous := json.RawMessage(`{"canvasId":"assistant-canvas","expectedRevision":1,"nodes":[{"title":"新图","Title":"其他","type":"image"}]}`)
	if _, err := scope.ExecuteWrite(ctx, f.editor, "canvas.nodes.create", "ambiguous", ambiguous); operations.AsError(err).Reason != "invalid_params" {
		t.Fatalf("case-aliased keys accepted: %v", err)
	}
	turnID := scope.TurnID()
	if _, err := f.workspace.RestoreAssistantCanvas(ctx, f.outsider, turnID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other team restored turn: %v", err)
	}
	if _, err := f.workspace.RestoreAssistantCanvas(ctx, f.otherEditor, turnID); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other member restored turn: %v", err)
	}
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	connection, err := f.workspace.db.DB()
	if err != nil {
		t.Fatal(err)
	}
	if err := connection.Close(); err != nil {
		t.Fatal(err)
	}
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: dsn})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	reopened, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = reopened.Close() })
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	restored, err := workspace.RestoreAssistantCanvas(ctx, f.editor, turnID)
	if err != nil {
		t.Fatal(err)
	}
	replay, err := assistantWrite(t, restored, f.editor, "canvas.nodes.create", "stable-create", params)
	if err != nil || !replay.Replayed || replay.PayloadHash != first.PayloadHash || string(replay.Result) != string(first.Result) || createdAssistantNode(t, replay) != nodeID {
		t.Fatalf("replay after restart: %+v %v", replay, err)
	}
	read, err := restored.ReadReceipt(ctx, f.editor, "stable-create")
	if err != nil || !read.Replayed || string(read.Result) != string(first.Result) {
		t.Fatalf("read receipt after restart: %+v %v", read, err)
	}
	changed := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "不同", "type": "image"}}}
	_, err = assistantWrite(t, restored, f.editor, "canvas.nodes.create", "stable-create", changed)
	requireAssistantReason(t, err, "operation_id_reused_with_different_payload")
	_, err = assistantWrite(t, restored, f.editor, "canvas.node.delete", "stable-create", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodeId": nodeID})
	requireAssistantReason(t, err, "operation_id_reused_with_different_payload")
	document, err := workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || !strings.Contains(string(document), "9007199254740993") || strings.Count(string(document), nodeID) != 1 {
		t.Fatalf("replay changed canvas or lost precision: %s %v", document, err)
	}
	if revision, err := workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 2 {
		t.Fatalf("revision after replay: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnConcurrentSameOperation(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	raw := json.RawMessage(`{"canvasId":"assistant-canvas","expectedRevision":1,"nodes":[{"title":"并发创建","type":"image"}]}`)
	const callers = 8
	start := make(chan struct{})
	type outcome struct {
		receipt AssistantWriteReceipt
		err     error
	}
	outcomes := make(chan outcome, callers)
	var group sync.WaitGroup
	for i := 0; i < callers; i++ {
		group.Add(1)
		go func() {
			defer group.Done()
			<-start
			receipt, err := scope.ExecuteWrite(context.Background(), f.editor, "canvas.nodes.create", "concurrent-create", raw)
			outcomes <- outcome{receipt, err}
		}()
	}
	close(start)
	group.Wait()
	close(outcomes)
	var first int
	var output string
	for item := range outcomes {
		if item.err != nil {
			t.Fatalf("concurrent write: %v", item.err)
		}
		if !item.receipt.Replayed {
			first++
		}
		if output == "" {
			output = string(item.receipt.Result)
		} else if output != string(item.receipt.Result) {
			t.Fatal("concurrent replay returned different result")
		}
	}
	if first != 1 {
		t.Fatalf("executed %d times", first)
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 2 {
		t.Fatalf("concurrent revision: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnConcurrentSeparateConnections(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	first, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Exec("PRAGMA journal_mode=WAL").Error; err != nil {
		t.Fatal(err)
	}
	dsn := f.workspace.db.Dialector.(*sqlite.Dialector).DSN
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: dsn})
	if err != nil {
		t.Fatal(err)
	}
	if err := database.ConfigurePool(db); err != nil {
		t.Fatal(err)
	}
	connection, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = connection.Close() })
	secondWorkspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	second, err := secondWorkspace.RestoreAssistantCanvas(ctx, f.editor, first.TurnID())
	if err != nil {
		t.Fatal(err)
	}
	raw := json.RawMessage(`{"canvasId":"assistant-canvas","expectedRevision":1,"nodes":[{"title":"双连接创建","type":"image"}]}`)
	type outcome struct {
		receipt AssistantWriteReceipt
		err     error
	}
	outcomes := make(chan outcome, 2)
	start := make(chan struct{})
	for _, scope := range []*AssistantCanvas{first, second} {
		go func(scope *AssistantCanvas) {
			<-start
			receipt, err := scope.ExecuteWrite(ctx, f.editor, "canvas.nodes.create", "separate-connections", raw)
			outcomes <- outcome{receipt, err}
		}(scope)
	}
	close(start)
	accepted := 0
	for i := 0; i < 2; i++ {
		item := <-outcomes
		if item.err != nil {
			message := strings.ToLower(item.err.Error())
			if !strings.Contains(message, "locked") && !strings.Contains(message, "busy") {
				t.Fatalf("unexpected concurrent error: %v", item.err)
			}
			continue
		}
		if !item.receipt.Replayed {
			accepted++
		}
	}
	recovered, err := second.ExecuteWrite(ctx, f.editor, "canvas.nodes.create", "separate-connections", raw)
	if err != nil || !recovered.Replayed || accepted != 1 {
		t.Fatalf("concurrent recovery: accepted=%d receipt=%+v err=%v", accepted, recovered, err)
	}
	document, err := f.workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || strings.Count(string(document), "双连接创建") != 1 {
		t.Fatalf("separate connections duplicated node: %s %v", document, err)
	}
}

func TestTeamAssistantTurnPermissionAndClosure(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	if _, err := f.workspace.BindAssistantCanvas(ctx, f.viewer, "assistant-canvas", AssistantEdit); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer edit turn: %v", err)
	}
	readOnly, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantRead)
	if err != nil {
		t.Fatal(err)
	}
	params := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodeId": "text-node", "patch": map[string]any{"content": "test"}}
	if _, err := assistantWrite(t, readOnly, f.editor, "canvas.node.update", "read-only-write", params); !errors.Is(err, ErrForbidden) {
		t.Fatalf("read-only turn wrote: %v", err)
	}
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	first, err := assistantWrite(t, scope, f.editor, "canvas.node.update", "accepted", params)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, nil); err != nil {
		t.Fatal(err)
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.node.update", "accepted", params); !errors.Is(err, ErrForbidden) {
		t.Fatalf("downgraded member replayed write: %v", err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleEditor, nil); err != nil {
		t.Fatal(err)
	}
	if err := scope.End(ctx, f.editor); err != nil {
		t.Fatal(err)
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.node.update", "accepted", params); operations.AsError(err).Reason != "team_turn_closed" {
		t.Fatalf("closed turn executed: %v", err)
	}
	if _, err := scope.Execute(ctx, f.editor, "canvas.get", json.RawMessage(`{"canvasId":"assistant-canvas"}`)); operations.AsError(err).Reason != "team_turn_closed" {
		t.Fatalf("closed turn read: %v", err)
	}
	receipt, err := scope.ReadReceipt(ctx, f.editor, "accepted")
	if err != nil || string(receipt.Result) != string(first.Result) {
		t.Fatalf("closed turn receipt: %+v %v", receipt, err)
	}
	if _, err := scope.ReadReceipt(ctx, f.outsider, "accepted"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("other team read receipt: %v", err)
	}
	if err := f.service.UpdateMember(f.teamID, f.editorID, f.owner, RoleViewer, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ReadReceipt(ctx, f.editor, "accepted"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked member read receipt: %v", err)
	}
}

func TestTeamAssistantTurnReceiptFailureRollsBackCanvas(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Exec(`CREATE TRIGGER fail_assistant_receipt BEFORE INSERT ON dxtv_team_assistant_receipts BEGIN SELECT RAISE(ABORT, 'synthetic receipt failure'); END`).Error; err != nil {
		t.Fatal(err)
	}
	params := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "必须回滚", "type": "image"}}}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "rollback", params); err == nil {
		t.Fatal("write succeeded despite receipt failure")
	}
	if _, err := scope.ReadReceipt(context.Background(), f.editor, "rollback"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("failed transaction left receipt: %v", err)
	}
	document, err := f.workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || strings.Contains(string(document), "必须回滚") {
		t.Fatalf("failed receipt left canvas mutation: %s %v", document, err)
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 1 {
		t.Fatalf("rollback revision: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnGraphActionsAndProtectedTask(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	create := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "新图片", "type": "image"}}}
	created, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "graph-create", create)
	if err != nil {
		t.Fatal(err)
	}
	id := createdAssistantNode(t, created)
	connect := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 2, "fromNodeId": "text-node", "toNodeId": id}
	edge, err := assistantWrite(t, scope, f.editor, "canvas.edge.create", "graph-connect", connect)
	if err != nil || !strings.Contains(string(edge.Result), `"revision":3`) {
		t.Fatalf("connect: %s %v", edge.Result, err)
	}
	replay, err := assistantWrite(t, scope, f.editor, "canvas.edge.create", "graph-connect", connect)
	if err != nil || !replay.Replayed || string(replay.Result) != string(edge.Result) {
		t.Fatalf("connect replay: %+v %v", replay, err)
	}
	connect["expectedRevision"] = 3
	duplicate, err := assistantWrite(t, scope, f.editor, "canvas.edge.create", "graph-duplicate", connect)
	if err != nil || !strings.Contains(string(duplicate.Result), `"created":false`) {
		t.Fatalf("duplicate connect: %s %v", duplicate.Result, err)
	}
	deleted, err := assistantWrite(t, scope, f.editor, "canvas.node.delete", "graph-delete", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 3, "nodeId": id})
	if err != nil || !strings.Contains(string(deleted.Result), `"revision":4`) {
		t.Fatalf("delete: %s %v", deleted.Result, err)
	}
	document, err := f.workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || strings.Contains(string(document), id) || !strings.Contains(string(document), "9007199254740993") {
		t.Fatalf("graph actions damaged canvas: %s %v", document, err)
	}

	pending := json.RawMessage(`{"id":"protected-canvas","revision":0,"title":"保护测试","nodes":[{"id":"pending","type":"image","title":"生成中","metadata":{"taskId":"synthetic-task","status":"loading"}}],"connections":[]}`)
	if _, err := f.workspace.CreateCanvas(f.editor, pending); err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "synthetic-task", UserID: f.teamID, ProjectID: "protected-canvas", Status: model.TaskStatusRunning}
	charge := model.TeamGenerationCharge{ID: "synthetic-charge", TeamID: f.teamID, MemberID: f.editorID, OperationID: "synthetic-op", RequestHash: "fixture", CanvasID: "protected-canvas", NodeID: "pending", TaskID: task.ID, RouteRun: 1, Status: "reserved"}
	if err := f.workspace.db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	protected, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "protected-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	_, err = assistantWrite(t, protected, f.editor, "canvas.node.delete", "protected-delete", map[string]any{"canvasId": "protected-canvas", "expectedRevision": 1, "nodeId": "pending"})
	var appError *kernel.AppError
	if !errors.As(err, &appError) || appError.Status != http.StatusConflict {
		t.Fatalf("protected node deleted: %v", err)
	}
	if _, err := protected.ReadReceipt(ctx, f.editor, "protected-delete"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("failed deletion left receipt: %v", err)
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "protected-canvas"); err != nil || revision != 1 {
		t.Fatalf("protected canvas changed: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnGraphRejectsInvalidChanges(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	created, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "two-images", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "图一", "type": "image"}, map[string]any{"title": "图二", "type": "image"}}})
	if err != nil {
		t.Fatal(err)
	}
	var result struct {
		Created []struct {
			ID string `json:"id"`
		} `json:"created"`
	}
	if err := json.Unmarshal(created.Result, &result); err != nil || len(result.Created) != 2 {
		t.Fatalf("create images: %s %v", created.Result, err)
	}
	first, second := result.Created[0].ID, result.Created[1].ID
	if _, err := assistantWrite(t, scope, f.editor, "canvas.edge.create", "forward", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 2, "fromNodeId": first, "toNodeId": second}); err != nil {
		t.Fatal(err)
	}
	_, err = assistantWrite(t, scope, f.editor, "canvas.edge.create", "cycle", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 3, "fromNodeId": second, "toNodeId": first})
	requireAssistantReason(t, err, "cycle")
	if _, err := assistantWrite(t, scope, f.editor, "canvas.edge.create", "wrong-direction", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 3, "fromNodeId": first, "toNodeId": "text-node"}); err == nil {
		t.Fatal("invalid connection direction accepted")
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "plugin-data", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 3, "nodes": []any{map[string]any{"title": "注入", "type": "image", "pluginData": map[string]any{"taskId": "forged"}}}}); err == nil {
		t.Fatal("unrecognized creation fields accepted")
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 3 {
		t.Fatalf("rejected graph changes advanced revision: %d %v", revision, err)
	}

	container := json.RawMessage(`{"id":"container-canvas","revision":0,"title":"容器","nodes":[{"id":"frame","type":"frame","title":"背板","metadata":{}},{"id":"child","type":"text","title":"子节点","parentId":"frame","metadata":{}}],"connections":[]}`)
	if _, err := f.workspace.CreateCanvas(f.editor, container); err != nil {
		t.Fatal(err)
	}
	bound, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "container-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	_, err = assistantWrite(t, bound, f.editor, "canvas.node.delete", "delete-container", map[string]any{"canvasId": "container-canvas", "expectedRevision": 1, "nodeId": "frame"})
	requireAssistantReason(t, err, "node_has_children")
}

func TestTeamAssistantTurnLostReceiptDoesNotCreateAgain(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	params := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "不会重复", "type": "image"}}}
	first, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "lost-receipt", params)
	if err != nil {
		t.Fatal(err)
	}
	id := createdAssistantNode(t, first)
	if _, err := assistantWrite(t, scope, f.editor, "canvas.node.update", "rename-created", map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 2, "nodeId": id, "patch": map[string]any{"title": "已重命名"}}); err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Where("turn_id = ? AND operation_id = ?", scope.TurnID(), "lost-receipt").Delete(&model.TeamAssistantReceipt{}).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ReadReceipt(context.Background(), f.editor, "lost-receipt"); operations.AsError(err).Reason != "receipt_missing" {
		t.Fatalf("lost receipt was not detected: %v", err)
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "lost-receipt", params); operations.AsError(err).Reason != "receipt_missing" {
		t.Fatalf("lost receipt was re-executed: %v", err)
	}
	params["expectedRevision"] = 3
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "lost-receipt", params); operations.AsError(err).Reason != "operation_id_reused_with_different_payload" {
		t.Fatalf("lost receipt allowed changed request: %v", err)
	}
	document, err := f.workspace.Canvas(f.editor, "assistant-canvas")
	if err != nil || strings.Count(string(document), id) != 1 || strings.Contains(string(document), "不会重复") || strings.Count(string(document), "已重命名") != 1 {
		t.Fatalf("lost receipt caused duplicate: %s %v", document, err)
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 3 {
		t.Fatalf("lost receipt advanced revision: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnMissingOperationRecordFailsClosed(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	scope, err := f.workspace.BindAssistantCanvas(context.Background(), f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	params := map[string]any{"canvasId": "assistant-canvas", "expectedRevision": 1, "nodes": []any{map[string]any{"title": "身份保护", "type": "image"}}}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "orphan-receipt", params); err != nil {
		t.Fatal(err)
	}
	if err := f.workspace.db.Where("turn_id = ? AND operation_id = ?", scope.TurnID(), "orphan-receipt").Delete(&model.TeamAssistantOperation{}).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := scope.ReadReceipt(context.Background(), f.editor, "orphan-receipt"); operations.AsError(err).Reason != "operation_record_missing" {
		t.Fatalf("missing identity record: %v", err)
	}
	if _, err := assistantWrite(t, scope, f.editor, "canvas.nodes.create", "orphan-receipt", params); operations.AsError(err).Reason != "operation_record_missing" {
		t.Fatalf("orphan receipt was re-executed: %v", err)
	}
	if revision, err := f.workspace.CanvasRevision(f.editor, "assistant-canvas"); err != nil || revision != 2 {
		t.Fatalf("orphan receipt changed canvas: %d %v", revision, err)
	}
}

func TestTeamAssistantTurnProtectsIncompleteTaskBindings(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	for _, item := range []struct {
		canvasID, nodeID, taskID string
		status                   model.TaskStatus
		withCharge               bool
		metadata                 string
	}{
		{"reserved-canvas", "reserved-node", "reserved-task", model.TaskStatusSucceeded, true, `{}`},
		{"running-canvas", "running-node", "running-task", model.TaskStatusRunning, false, `{"taskId":"running-task"}`},
	} {
		document := json.RawMessage(`{"id":"` + item.canvasID + `","revision":0,"title":"保护","nodes":[{"id":"` + item.nodeID + `","type":"image","title":"任务节点","metadata":` + item.metadata + `}],"connections":[]}`)
		if _, err := f.workspace.CreateCanvas(f.editor, document); err != nil {
			t.Fatal(err)
		}
		task := model.Task{ID: item.taskID, UserID: f.teamID, ProjectID: item.canvasID, Status: item.status}
		if err := f.workspace.db.Create(&task).Error; err != nil {
			t.Fatal(err)
		}
		if item.withCharge {
			charge := model.TeamGenerationCharge{ID: "reserved-charge", TeamID: f.teamID, MemberID: f.editorID, OperationID: "reserved-op", RequestHash: "fixture", CanvasID: item.canvasID, NodeID: item.nodeID, TaskID: item.taskID, RouteRun: 1, Status: "reserved"}
			if err := f.workspace.db.Create(&charge).Error; err != nil {
				t.Fatal(err)
			}
		}
		scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, item.canvasID, AssistantEdit)
		if err != nil {
			t.Fatal(err)
		}
		_, err = assistantWrite(t, scope, f.editor, "canvas.node.delete", "protected-delete", map[string]any{"canvasId": item.canvasID, "expectedRevision": 1, "nodeId": item.nodeID})
		var appError *kernel.AppError
		if !errors.As(err, &appError) || appError.Status != http.StatusConflict {
			t.Fatalf("%s missing protection: %v", item.canvasID, err)
		}
		if revision, err := f.workspace.CanvasRevision(f.editor, item.canvasID); err != nil || revision != 1 {
			t.Fatalf("%s changed: %d %v", item.canvasID, revision, err)
		}
	}
}

func TestTeamAssistantTurnConcurrentClosure(t *testing.T) {
	f := newAssistantCanvasFixture(t)
	ctx := context.Background()
	scope, err := f.workspace.BindAssistantCanvas(ctx, f.editor, "assistant-canvas", AssistantEdit)
	if err != nil {
		t.Fatal(err)
	}
	raw := json.RawMessage(`{"canvasId":"assistant-canvas","expectedRevision":1,"nodeId":"text-node","patch":{"content":"并发"}}`)
	start := make(chan struct{})
	writes := make(chan error, 1)
	ends := make(chan error, 1)
	go func() {
		<-start
		_, err := scope.ExecuteWrite(ctx, f.editor, "canvas.node.update", "concurrent-close", raw)
		writes <- err
	}()
	go func() { <-start; ends <- scope.End(ctx, f.editor) }()
	close(start)
	writeErr, endErr := <-writes, <-ends
	if endErr != nil {
		t.Fatal(endErr)
	}
	if writeErr != nil && operations.AsError(writeErr).Reason != "team_turn_closed" {
		t.Fatalf("unexpected concurrent write error: %v", writeErr)
	}
	if _, err := scope.ExecuteWrite(ctx, f.editor, "canvas.node.update", "after-close", raw); operations.AsError(err).Reason != "team_turn_closed" {
		t.Fatalf("write after concurrent close: %v", err)
	}
	_, receiptErr := scope.ReadReceipt(ctx, f.editor, "concurrent-close")
	if writeErr == nil && receiptErr != nil || writeErr != nil && !errors.Is(receiptErr, gorm.ErrRecordNotFound) {
		t.Fatalf("receipt does not match write: write=%v receipt=%v", writeErr, receiptErr)
	}
}

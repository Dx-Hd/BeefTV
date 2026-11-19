package team

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"reflect"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type canvasCopyFixture struct {
	members   *Service
	db        *gorm.DB
	workspace *CanvasWorkspace
	teamID    string
	owner     Principal
	editor    string
	viewer    string
	outsider  string
	memberID  string
}

func newCanvasCopyFixture(t *testing.T) canvasCopyFixture {
	t.Helper()
	members, db, group, owner := fixture(t)
	join := func(teamID, login, role string) (model.TeamMember, string) {
		t.Helper()
		_, invite, err := members.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := members.Join(invite, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	member, editor := join(group.ID, "copy-editor", RoleEditor)
	_, viewer := join(group.ID, "copy-viewer", RoleViewer)
	foreign, err := members.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	_, outsider := join(foreign.ID, "copy-outsider", RoleEditor)
	for _, resource := range []model.Resource{
		{ID: "copy-preview", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady},
		{ID: "copy-render", UserID: group.ID, Kind: "image", Status: model.ResourceStatusReady},
		{ID: "foreign-preview", UserID: foreign.ID, Kind: "image", Status: model.ResourceStatusReady},
	} {
		if err := db.Create(&resource).Error; err != nil {
			t.Fatal(err)
		}
	}
	return canvasCopyFixture{members: members, db: db, workspace: NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil), teamID: group.ID, owner: owner, editor: editor, viewer: viewer, outsider: outsider, memberID: member.ID}
}

func (f canvasCopyFixture) makeSource(t *testing.T, canvasID string) []byte {
	t.Helper()
	firstID, secondID := canvasID+"-one", canvasID+"-two"
	document := map[string]any{
		"id": canvasID, "revision": 0, "title": "源画布", "nodes": []any{
			map[string]any{"id": "draw-one", "type": "drawing", "metadata": map[string]any{"drawingId": firstID, "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}},
			map[string]any{"id": "draw-two", "type": "drawing", "metadata": map[string]any{"drawingId": secondID, "drawingRevision": 1, "drawingShapeCount": 1, "drawingPageCount": 1}},
			map[string]any{"id": "text", "type": "text", "metadata": map[string]any{"content": "保留内容", "taskId": "old-task", "taskStatus": "succeeded"}},
		}, "connections": []any{},
	}
	raw, _ := json.Marshal(document)
	if _, err := f.workspace.CreateCanvas(f.editor, raw); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{firstID, secondID} {
		payload, _ := json.Marshal(map[string]any{"drawingId": id, "engine": "excalidraw", "revision": 0, "snapshot": map[string]any{"elements": []any{map[string]any{"id": id}}}, "shapeCount": 1, "pageCount": 1, "previewResourceId": "copy-preview", "render": map[string]any{"resourceId": "copy-render", "storageKey": "resource:copy-render", "pageId": "page", "width": 8, "height": 8, "mimeType": "image/png", "background": "white"}})
		if _, err := f.workspace.SaveDrawing(f.editor, canvasID, id, payload); err != nil {
			t.Fatal(err)
		}
	}
	request, _ := json.Marshal(CanvasCopyRequest{SourceCanvasID: canvasID, SourceRevision: 1, Drawings: []CanvasCopyDrawingRequest{{DrawingID: firstID, Revision: 1}, {DrawingID: secondID, Revision: 1}}})
	return request
}

func requireCanvasCopyConflict(t *testing.T, err error) {
	t.Helper()
	var appError *kernel.AppError
	if !errors.As(err, &appError) || appError.Status != http.StatusConflict {
		t.Fatalf("expected conflict, got %v", err)
	}
}

func TestTeamCanvasCopyRejectsUnboundArtCritiqueResult(t *testing.T) {
	f := newCanvasCopyFixture(t)
	f.makeSource(t, "art-copy-source")
	service := canvas.New(repository.New(f.db), nil)
	source, err := service.UserCanvasProject(f.teamID, "art-copy-source")
	if err != nil {
		t.Fatal(err)
	}
	var document map[string]any
	if err := json.Unmarshal(source, &document); err != nil {
		t.Fatal(err)
	}
	nodes := document["nodes"].([]any)
	nodes[2].(map[string]any)["metadata"].(map[string]any)["artCritique"] = map[string]any{"schemaVersion": 1, "status": "complete", "report": map[string]any{"summary": "原画布报告"}}
	patch, _ := json.Marshal(map[string]any{"nodes": nodes})
	if _, _, err := service.CommitUserCanvasDocument(f.teamID, "art-copy-source", 1, patch); err != nil {
		t.Fatal(err)
	}
	raw, _ := json.Marshal(CanvasCopyRequest{SourceCanvasID: "art-copy-source", SourceRevision: 2, Drawings: []CanvasCopyDrawingRequest{{DrawingID: "art-copy-source-one", Revision: 1}, {DrawingID: "art-copy-source-two", Revision: 1}}})
	if _, err := f.workspace.CopyCanvasWithDrawings(f.editor, "art-copy-operation", raw); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("unbound report was copied: %v", err)
	}
}

func TestTeamCanvasDrawingCopyAtomicReplayAndPermissions(t *testing.T) {
	f := newCanvasCopyFixture(t)
	raw := f.makeSource(t, "copy-source")
	result, err := f.workspace.CopyCanvasWithDrawings(f.editor, "copy-operation", raw)
	if err != nil {
		t.Fatal(err)
	}
	if result.SourceCanvasID != "copy-source" || result.SourceRevision != 1 || result.CanvasID == "copy-source" || result.CanvasRevision != 2 || len(result.Drawings) != 2 || len(result.RequestHash) != 64 {
		t.Fatalf("unexpected receipt: %+v", result)
	}
	seen := map[string]bool{}
	for _, drawing := range result.Drawings {
		if drawing.DrawingID == drawing.SourceDrawingID || drawing.Revision != 1 || drawing.SourceRevision != 1 || len(drawing.SnapshotHash) != 64 || seen[drawing.DrawingID] {
			t.Fatalf("invalid drawing receipt: %+v", drawing)
		}
		seen[drawing.DrawingID] = true
		original, err := f.workspace.Drawing(f.editor, "copy-source", drawing.SourceDrawingID)
		if err != nil {
			t.Fatal(err)
		}
		copied, err := f.workspace.Drawing(f.editor, result.CanvasID, drawing.DrawingID)
		if err != nil || !sameCanvasCopyJSON(original.Snapshot, copied.Snapshot) || copied.PreviewResourceID != "copy-preview" || !sameCanvasCopyValue(original.Render, copied.Render) {
			t.Fatalf("copy mismatch: %+v %v", copied, err)
		}
	}
	copyDocument, err := f.workspace.Canvas(f.editor, result.CanvasID)
	if err != nil {
		t.Fatal(err)
	}
	if strings.Contains(string(copyDocument), "old-task") || !strings.Contains(string(copyDocument), "保留内容") || strings.Contains(string(copyDocument), `"drawingId":"copy-source-one"`) {
		t.Fatalf("copy document mismatch: %s", copyDocument)
	}
	replay, err := f.workspace.CopyCanvasWithDrawings(f.editor, "copy-operation", raw)
	if err != nil || !reflect.DeepEqual(replay, result) {
		t.Fatalf("replay=%+v err=%v", replay, err)
	}
	status, err := f.workspace.CanvasCopyStatus(f.editor, "copy-operation")
	if err != nil || !reflect.DeepEqual(status, result) {
		t.Fatalf("status=%+v err=%v", status, err)
	}
	changed := append(append([]byte{}, raw...), ' ')
	_, err = f.workspace.CopyCanvasWithDrawings(f.editor, "copy-operation", changed)
	requireCanvasCopyConflict(t, err)
	if _, err := f.workspace.CopyCanvasWithDrawings(f.viewer, "viewer-copy", raw); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer copied: %v", err)
	}
	if _, err := f.workspace.CanvasCopyStatus(f.viewer, "copy-operation"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer read receipt: %v", err)
	}
	if _, err := f.workspace.CopyCanvasWithDrawings(f.outsider, "foreign-copy", raw); err == nil {
		t.Fatal("other team copied source")
	}
	if _, err := f.workspace.CanvasCopyStatus(f.outsider, "copy-operation"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("other team read receipt: %v", err)
	}
	first := result.Drawings[0]
	payload := fmt.Sprintf(`{"drawingId":%q,"engine":"excalidraw","revision":1,"snapshot":{"elements":[{"id":"copy-edited"}]},"shapeCount":1,"pageCount":1}`, first.DrawingID)
	if _, err := f.workspace.SaveDrawing(f.editor, result.CanvasID, first.DrawingID, json.RawMessage(payload)); err != nil {
		t.Fatal(err)
	}
	original, err := f.workspace.Drawing(f.editor, "copy-source", first.SourceDrawingID)
	if err != nil || strings.Contains(string(original.Snapshot), "copy-edited") {
		t.Fatalf("copy overwrote source: %+v %v", original, err)
	}
	if err := f.members.UpdateMember(f.teamID, f.memberID, f.owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CanvasCopyStatus(f.editor, "copy-operation"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked member read receipt: %v", err)
	}
	if _, err := f.workspace.CopyCanvasWithDrawings(f.editor, "copy-operation", raw); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked member replayed: %v", err)
	}
}

func TestTeamCanvasDrawingCopyRejectsChangesAndRollsBack(t *testing.T) {
	f := newCanvasCopyFixture(t)
	raw := f.makeSource(t, "copy-source")
	payload := json.RawMessage(`{"drawingId":"copy-source-one","engine":"excalidraw","revision":1,"snapshot":{"elements":[{"id":"changed"}]},"shapeCount":1,"pageCount":1}`)
	if _, err := f.workspace.SaveDrawing(f.editor, "copy-source", "copy-source-one", payload); err != nil {
		t.Fatal(err)
	}
	_, err := f.workspace.CopyCanvasWithDrawings(f.editor, "changed-drawing", raw)
	requireCanvasCopyConflict(t, err)
	var drawingError *kernel.AppError
	if !errors.As(err, &drawingError) || drawingError.Reason != "team_canvas_copy_source_changed" {
		t.Fatalf("changed drawing was not a definitive rejection: %v", err)
	}
	if _, err := f.workspace.CanvasCopyStatus(f.editor, "changed-drawing"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("failed copy left receipt: %v", err)
	}
	if _, _, err := f.workspace.CommitCanvas(f.editor, "copy-source", 1, json.RawMessage(`{"title":"updated"}`)); err != nil {
		t.Fatal(err)
	}
	_, err = f.workspace.CopyCanvasWithDrawings(f.editor, "changed-canvas", raw)
	requireCanvasCopyConflict(t, err)
	var canvasError *kernel.AppError
	if !errors.As(err, &canvasError) || canvasError.Reason != "team_canvas_copy_source_changed" {
		t.Fatalf("changed canvas was not a definitive rejection: %v", err)
	}
	var count int64
	if err := f.db.Model(&model.CanvasProject{}).Where("user_id = ?", f.teamID).Count(&count).Error; err != nil || count != 1 {
		t.Fatalf("partial canvas after conflict: %d %v", count, err)
	}

	raw = f.makeSource(t, "rollback-source")
	if err := f.db.Exec(`CREATE TRIGGER synthetic_copy_receipt_failure BEFORE INSERT ON team_canvas_copy_receipts BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END`).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CopyCanvasWithDrawings(f.editor, "failed-receipt", raw); err == nil {
		t.Fatal("copy succeeded without receipt")
	}
	if err := f.db.Model(&model.CanvasProject{}).Where("user_id = ?", f.teamID).Count(&count).Error; err != nil || count != 2 {
		t.Fatalf("receipt failure left canvas: %d %v", count, err)
	}
	if err := f.db.Model(&model.CanvasDrawing{}).Where("user_id = ?", f.teamID).Count(&count).Error; err != nil || count != 4 {
		t.Fatalf("receipt failure left drawings: %d %v", count, err)
	}
}

func TestTeamCanvasDrawingCopyRejectsForeignResources(t *testing.T) {
	f := newCanvasCopyFixture(t)
	raw := f.makeSource(t, "copy-source")
	if err := f.db.Model(&model.CanvasDrawing{}).Where("user_id = ? AND canvas_id = ? AND drawing_id = ?", f.teamID, "copy-source", "copy-source-one").UpdateColumn("preview_resource_id", "foreign-preview").Error; err != nil {
		t.Fatal(err)
	}
	_, err := f.workspace.CopyCanvasWithDrawings(f.editor, "foreign-resource", raw)
	requireCanvasCopyConflict(t, err)
	var count int64
	if err := f.db.Model(&model.CanvasProject{}).Where("user_id = ?", f.teamID).Count(&count).Error; err != nil || count != 1 {
		t.Fatalf("foreign resource created copy: %d %v", count, err)
	}
}

func TestTeamCanvasDrawingCopyConcurrentSameOperation(t *testing.T) {
	f := newCanvasCopyFixture(t)
	raw := f.makeSource(t, "copy-source")
	start := make(chan struct{})
	errorsOut := make(chan error, 2)
	for i := 0; i < 2; i++ {
		go func() {
			<-start
			_, err := f.workspace.CopyCanvasWithDrawings(f.editor, "same-operation", raw)
			errorsOut <- err
		}()
	}
	close(start)
	first, second := <-errorsOut, <-errorsOut
	if first != nil && second != nil {
		t.Fatalf("neither copy completed: %v; %v", first, second)
	}
	result, err := f.workspace.CanvasCopyStatus(f.editor, "same-operation")
	if err != nil {
		t.Fatal(err)
	}
	replayed, err := f.workspace.CopyCanvasWithDrawings(f.editor, "same-operation", raw)
	if err != nil || !reflect.DeepEqual(result, replayed) {
		t.Fatalf("replay=%+v err=%v", replayed, err)
	}
	var count int64
	if err := f.db.Model(&model.CanvasProject{}).Where("user_id = ?", f.teamID).Count(&count).Error; err != nil || count != 2 {
		t.Fatalf("same operation created multiple targets: %d %v", count, err)
	}
}

func TestTeamCanvasDrawingCopyConcurrentSave(t *testing.T) {
	f := newCanvasCopyFixture(t)
	for i := 0; i < 6; i++ {
		canvasID := fmt.Sprintf("copy-race-%d", i)
		raw := f.makeSource(t, canvasID)
		start := make(chan struct{})
		type outcome struct {
			result CanvasCopyResult
			err    error
		}
		copied := make(chan outcome, 1)
		saved := make(chan error, 1)
		go func() {
			<-start
			result, err := f.workspace.CopyCanvasWithDrawings(f.editor, fmt.Sprintf("copy-race-%d", i), raw)
			copied <- outcome{result, err}
		}()
		go func() {
			<-start
			drawingID := canvasID + "-one"
			payload := fmt.Sprintf(`{"drawingId":%q,"engine":"excalidraw","revision":1,"snapshot":{"elements":[{"id":"concurrent"}]},"shapeCount":1,"pageCount":1}`, drawingID)
			_, err := f.workspace.SaveDrawing(f.editor, canvasID, drawingID, json.RawMessage(payload))
			saved <- err
		}()
		close(start)
		copyOutcome, saveErr := <-copied, <-saved
		if copyOutcome.err != nil && !strings.Contains(strings.ToLower(copyOutcome.err.Error()), "locked") {
			requireCanvasCopyConflict(t, copyOutcome.err)
		}
		if saveErr != nil && !strings.Contains(strings.ToLower(saveErr.Error()), "locked") {
			t.Fatalf("save error: %v", saveErr)
		}
		if copyOutcome.err == nil {
			for _, drawing := range copyOutcome.result.Drawings {
				copiedDrawing, err := f.workspace.Drawing(f.editor, copyOutcome.result.CanvasID, drawing.DrawingID)
				if err != nil || strings.Contains(string(copiedDrawing.Snapshot), "concurrent") {
					t.Fatalf("copy captured unconfirmed version: %+v %v", copiedDrawing, err)
				}
			}
		}
	}
}

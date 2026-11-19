package team

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/platform"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type drawingPolicyFixture struct {
	policy platform.RuntimePolicySetting
	err    error
}

func (p drawingPolicyFixture) RuntimePolicy() (platform.RuntimePolicySetting, error) {
	return p.policy, p.err
}

func TestDrawingMaxBodyBytesUsesStructuredQuota(t *testing.T) {
	policy := platform.DefaultRuntimePolicy()
	policy.Resource.StructuredDataMB = 9
	workspace := &CanvasWorkspace{policy: drawingPolicyFixture{policy: policy}}
	if limit, err := workspace.DrawingMaxBodyBytes(); err != nil || limit != (9<<20)+(64<<10) {
		t.Fatalf("drawing body limit = %d: %v", limit, err)
	}
	failure := errors.New("policy unavailable")
	workspace.policy = drawingPolicyFixture{err: failure}
	if _, err := workspace.DrawingMaxBodyBytes(); !errors.Is(err, failure) {
		t.Fatalf("policy error was not propagated: %v", err)
	}
}

func TestProtectCanvasDrawingsFromDelete(t *testing.T) {
	members, db, group, owner := fixture(t)
	_, invite, err := members.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := members.Join(invite, "drawing-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	for _, document := range []json.RawMessage{
		json.RawMessage(`{"id":"drawing-canvas","revision":0,"title":"绘图","nodes":[{"id":"node","type":"drawing","metadata":{"drawingId":"sketch"}}],"connections":[]}`),
		json.RawMessage(`{"id":"empty-canvas","revision":0,"title":"空","nodes":[],"connections":[]}`),
	} {
		if _, err := workspace.CreateCanvas(token, document); err != nil {
			t.Fatal(err)
		}
	}
	protect := func(id string) error {
		return db.Transaction(func(tx *gorm.DB) error { return workspace.protectCanvasDrawingsFromDelete(tx, group.ID, id) })
	}
	requireConflict := func(err error) {
		t.Helper()
		var appError *kernel.AppError
		if !errors.As(err, &appError) || appError.Status != http.StatusConflict {
			t.Fatalf("expected drawing protection conflict: %v", err)
		}
	}
	if err := protect("empty-canvas"); err != nil {
		t.Fatalf("empty canvas blocked: %v", err)
	}
	requireConflict(protect("drawing-canvas"))
	if _, err := workspace.SaveDrawing(token, "drawing-canvas", "sketch", json.RawMessage(`{"drawingId":"sketch","engine":"excalidraw","revision":0,"snapshot":{"elements":[{"id":"shape"}]}}`)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := workspace.CommitCanvas(token, "drawing-canvas", 1, json.RawMessage(`{"nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	requireConflict(protect("drawing-canvas"))
	if _, err := workspace.Drawing(token, "drawing-canvas", "sketch"); err != nil {
		t.Fatalf("orphaned drawing lost: %v", err)
	}
}

func TestTeamCanvasDeleteConcurrentDrawingWrite(t *testing.T) {
	members, db, group, owner := fixture(t)
	join := func(login, role string) string {
		t.Helper()
		_, invite, err := members.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, login, login, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	editor := join("drawing-writer", RoleEditor)
	admin := join("drawing-admin", RoleAdmin)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	type result struct {
		operation string
		err       error
	}
	isExpectedError := func(err error) bool {
		if err == nil || errors.Is(err, gorm.ErrRecordNotFound) {
			return true
		}
		var appError *kernel.AppError
		if errors.As(err, &appError) && (appError.Status == http.StatusConflict || appError.Status == http.StatusNotFound) {
			return true
		}
		return strings.Contains(strings.ToLower(err.Error()), "locked")
	}
	for _, hasNode := range []bool{true, false} {
		for iteration := 0; iteration < 6; iteration++ {
			canvasID := fmt.Sprintf("race-%t-%d", hasNode, iteration)
			drawingID := fmt.Sprintf("drawing-%t-%d", hasNode, iteration)
			nodes := []any{}
			if hasNode {
				nodes = append(nodes, map[string]any{"id": "node", "type": "drawing", "metadata": map[string]any{"drawingId": drawingID}})
			}
			document, _ := json.Marshal(map[string]any{"id": canvasID, "revision": 0, "title": "并发画布", "nodes": nodes, "connections": []any{}})
			if _, err := workspace.CreateCanvas(editor, document); err != nil {
				t.Fatal(err)
			}
			drawingPayload := func(revision int, text string) json.RawMessage {
				raw, _ := json.Marshal(map[string]any{"drawingId": drawingID, "engine": "excalidraw", "revision": revision, "snapshot": map[string]any{"elements": []any{map[string]any{"id": text}}}})
				return raw
			}
			revision := 0
			if hasNode {
				if _, err := workspace.SaveDrawing(editor, canvasID, drawingID, drawingPayload(0, "before")); err != nil {
					t.Fatal(err)
				}
				revision = 1
			}
			start := make(chan struct{})
			outcomes := make(chan result, 2)
			go func() {
				<-start
				_, err := workspace.SaveDrawing(editor, canvasID, drawingID, drawingPayload(revision, "concurrent-edit"))
				outcomes <- result{"save", err}
			}()
			go func() {
				<-start
				outcomes <- result{"delete", workspace.DeleteCanvas(admin, canvasID, 1)}
			}()
			close(start)
			errorsByOperation := map[string]error{}
			for range 2 {
				outcome := <-outcomes
				errorsByOperation[outcome.operation] = outcome.err
			}
			saveErr, deleteErr := errorsByOperation["save"], errorsByOperation["delete"]
			if !isExpectedError(saveErr) || !isExpectedError(deleteErr) {
				t.Fatalf("unexpected concurrent result: save=%v delete=%v", saveErr, deleteErr)
			}
			if deleteErr == nil && (saveErr == nil || hasNode) {
				t.Fatalf("deleted canvas with an acknowledged or referenced drawing: save=%v delete=%v", saveErr, deleteErr)
			}
			if saveErr == nil {
				drawing, err := workspace.Drawing(editor, canvasID, drawingID)
				if err != nil || !strings.Contains(string(drawing.Snapshot), "concurrent-edit") {
					t.Fatalf("acknowledged drawing disappeared: %+v %v", drawing, err)
				}
			} else if hasNode {
				drawing, err := workspace.Drawing(editor, canvasID, drawingID)
				if err != nil || !strings.Contains(string(drawing.Snapshot), "before") {
					t.Fatalf("existing drawing disappeared: %+v %v", drawing, err)
				}
			}
		}
	}
}

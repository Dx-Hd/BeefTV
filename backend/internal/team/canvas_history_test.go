package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"testing"
	"time"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamCanvasHistoryProtectsOwnershipAndPendingTasks(t *testing.T) {
	service, db, group, owner := fixture(t)
	other, err := service.Create("owner", "另一团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) (model.TeamMember, string) {
		t.Helper()
		_, invitation, err := service.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := service.Join(invitation, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member, token
	}
	member, editor := join(group.ID, "history-editor", RoleEditor)
	_, viewer := join(group.ID, "history-viewer", RoleViewer)
	_, outsider := join(other.ID, "history-outsider", RoleEditor)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"history-canvas","revision":0,"title":"初始","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	patch := json.RawMessage(`{"title":"当前","nodes":[{"id":"pending-node","type":"image","metadata":{"taskId":"history-task","status":"loading"}}]}`)
	if _, _, err := workspace.CommitCanvas(editor, "history-canvas", 1, patch); err != nil {
		t.Fatal(err)
	}
	list, err := workspace.CanvasHistory(viewer, "history-canvas")
	if err != nil || len(list.Snapshots) != 1 || list.CurrentRevision != 2 {
		t.Fatalf("viewer history: %+v %v", list, err)
	}
	snapshotID := list.Snapshots[0].ID
	if snapshot, err := workspace.CanvasHistorySnapshot(viewer, "history-canvas", snapshotID); err != nil || snapshot == nil {
		t.Fatalf("viewer snapshot: %+v %v", snapshot, err)
	}
	if _, err := workspace.CanvasHistory(outsider, "history-canvas"); err == nil {
		t.Fatal("another team read canvas history")
	}
	revision := int64(2)
	if _, err := workspace.RestoreCanvasHistory(viewer, "history-canvas", snapshotID, &revision); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer restored canvas: %v", err)
	}
	stale := int64(1)
	if _, err := workspace.RestoreCanvasHistory(editor, "history-canvas", snapshotID, &stale); err == nil {
		t.Fatal("stale restore succeeded")
	}
	task := model.Task{ID: "history-task", UserID: group.ID, ProjectID: "history-canvas", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1}
	charge := model.TeamGenerationCharge{ID: "history-charge", TeamID: group.ID, MemberID: member.ID, OperationID: "history-op", RequestHash: "fixture", CanvasID: "history-canvas", NodeID: "pending-node", TaskID: task.ID, RouteRun: 1, Status: "reserved"}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	var conflict *kernel.AppError
	if _, err := workspace.RestoreCanvasHistory(editor, "history-canvas", snapshotID, &revision); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("restore removed a pending generation: %v", err)
	}
	if err := db.Model(&task).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&charge).Update("status", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	restored, err := workspace.RestoreCanvasHistory(editor, "history-canvas", snapshotID, &revision)
	if err != nil || restored.Revision != 3 || restored.Title != "初始" {
		t.Fatalf("restore: %+v %v", restored, err)
	}
}

package team

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"
	"sync"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamCanvasWithLocalApplicationHost(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	appService := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = appService.Close() })
	workspace := NewCanvasWorkspace(db, appService.CanvasService(), appService.ResourceService(), appService)
	created, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"host-canvas","revision":0,"title":"团队画布","nodes":[],"connections":[]}`))
	if err != nil || created.Revision != 1 {
		t.Fatalf("create with application host: %+v %v", created, err)
	}
	updated, _, err := workspace.CommitCanvas(token, "host-canvas", 1, json.RawMessage(`{"title":"已保存"}`))
	if err != nil || updated.Revision != 2 {
		t.Fatalf("commit with application host: %+v %v", updated, err)
	}
	if _, err := workspace.CreateAsset(token, json.RawMessage(`{"id":"host-asset","kind":"text","title":"素材","coverUrl":"","data":{"content":"内容"},"tags":[]}`)); err != nil {
		t.Fatalf("create asset with application host: %v", err)
	}
	document, err := workspace.Asset(token, "host-asset")
	if err != nil {
		t.Fatal(err)
	}
	var view struct {
		Revision string `json:"teamRevision"`
	}
	if err := json.Unmarshal(document, &view); err != nil {
		t.Fatal(err)
	}
	content := "修改后的内容"
	if _, err := workspace.EditAsset(token, "host-asset", view.Revision, "修改后的素材", &content); err != nil {
		t.Fatalf("edit asset with application host: %v", err)
	}
}

func TestTeamProjectsCanvasAssociation(t *testing.T) {
	s, db, first, owner := fixture(t)
	second, err := s.Create("owner", "其他团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) (string, string) {
		t.Helper()
		_, invite, err := s.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := s.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member.ID, token
	}
	editorID, editor := join(first.ID, "editor", RoleEditor)
	_, viewer := join(first.ID, "viewer", RoleViewer)
	_, outsider := join(second.ID, "outsider", RoleEditor)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	firstProject, err := workspace.CreateProject(editor, "第一项目")
	if err != nil {
		t.Fatal(err)
	}
	secondProject, err := workspace.CreateProject(editor, "第二项目")
	if err != nil {
		t.Fatal(err)
	}
	foreign, err := workspace.CreateProject(outsider, "其他团队项目")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateProject(viewer, "无权创建"); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer created project: %v", err)
	}
	if _, err := workspace.CreateProject(editor, "第一项目"); !errors.Is(err, ErrProjectNameTaken) {
		t.Fatalf("duplicate project name: %v", err)
	}
	var workflowCount int64
	if err := db.Model(&model.WorkflowInstance{}).Where("project_id = ?", firstProject.ID).Count(&workflowCount).Error; err != nil || workflowCount != 1 {
		t.Fatalf("missing default project workflow: %d %v", workflowCount, err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"project-canvas","revision":0,"title":"团队画布","nodes":[],"connections":[],"unknown":{"number":9007199254740993}}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(viewer, "project-canvas", firstProject.ID, 1); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer assigned canvas: %v", err)
	}
	if _, err := workspace.AssignCanvasProject(outsider, "project-canvas", foreign.ID, 1); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("outsider assigned canvas: %v", err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", foreign.ID, 1); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("assigned foreign project: %v", err)
	}
	saved, err := workspace.AssignCanvasProject(editor, "project-canvas", firstProject.ID, 1)
	if err != nil {
		t.Fatal(err)
	}
	var document struct {
		ProjectID string          `json:"projectId"`
		Revision  int64           `json:"revision"`
		Unknown   json.RawMessage `json:"unknown"`
	}
	if err := json.Unmarshal(saved, &document); err != nil || document.ProjectID != firstProject.ID || document.Revision != 2 || string(document.Unknown) != `{"number":9007199254740993}` {
		t.Fatalf("assigned canvas: %s %v", saved, err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", secondProject.ID, 1); err == nil {
		t.Fatal("stale revision changed project")
	}
	if _, _, err := workspace.CommitCanvas(editor, "project-canvas", 1, json.RawMessage(`{"title":"stale"}`)); err == nil {
		t.Fatal("stale draft overwrote project association")
	}
	if _, _, err := workspace.CommitCanvas(editor, "project-canvas", 2, json.RawMessage(`{"projectId":"foreign"}`)); !errors.Is(err, ErrInvalid) {
		t.Fatalf("canvas commit altered project directly: %v", err)
	}
	link := model.CanvasUnitLink{ID: "unit-link", ProjectID: firstProject.ID, CanvasID: "project-canvas", UnitID: "unit"}
	if err := db.Create(&link).Error; err != nil {
		t.Fatal(err)
	}
	var sourceBefore, targetBefore model.Project
	if err := db.First(&sourceBefore, "id = ?", firstProject.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&targetBefore, "id = ?", secondProject.ID).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", secondProject.ID, 2); err != nil {
		t.Fatal(err)
	}
	var sourceAfter, targetAfter model.Project
	if err := db.First(&sourceAfter, "id = ?", firstProject.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.First(&targetAfter, "id = ?", secondProject.ID).Error; err != nil {
		t.Fatal(err)
	}
	if sourceAfter.Revision != sourceBefore.Revision+1 || targetAfter.Revision != targetBefore.Revision+1 {
		t.Fatalf("project revisions not updated: %d %d -> %d %d", sourceBefore.Revision, targetBefore.Revision, sourceAfter.Revision, targetAfter.Revision)
	}
	if err := db.First(&link, "id = ?", "unit-link").Error; !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("old unit link remained: %v", err)
	}
	items, err := workspace.Projects(viewer)
	if err != nil || len(items) != 2 {
		t.Fatalf("team project list: %+v %v", items, err)
	}
	counts := map[string]int{}
	for _, item := range items {
		counts[item.ID] = item.CanvasCount
	}
	if counts[firstProject.ID] != 0 || counts[secondProject.ID] != 1 {
		t.Fatalf("incorrect canvas counts: %+v", counts)
	}
	if err := db.Model(&model.Project{}).Where("id = ?", firstProject.ID).Update("status", model.ProjectStatusArchived).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", firstProject.ID, 3); err == nil {
		t.Fatal("assigned archived project")
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", "", 3); err != nil {
		t.Fatal(err)
	}
	var current model.CanvasProject
	if err := db.First(&current, "id = ?", "project-canvas").Error; err != nil || current.ProjectID != "" || current.Revision != 4 {
		t.Fatalf("unassigned canvas: %+v %v", current, err)
	}
	if err := s.UpdateMember(first.ID, editorID, owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "project-canvas", secondProject.ID, 4); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked editor assigned canvas: %v", err)
	}
}

func TestTeamProjectManagementPreservesSharedContent(t *testing.T) {
	s, db, group, owner := fixture(t)
	join := func(name, role string) string {
		t.Helper()
		_, invite, err := s.Invite(group.ID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := s.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	admin, editor, viewer := join("admin", RoleAdmin), join("editor", RoleEditor), join("viewer", RoleViewer)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	item, err := workspace.CreateProject(editor, "待管理项目")
	if err != nil {
		t.Fatal(err)
	}
	other, err := workspace.CreateProject(editor, "已有项目")
	if err != nil {
		t.Fatal(err)
	}
	if err := workspace.RenameProject(viewer, item.ID, "越权改名", item.Revision); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer renamed project: %v", err)
	}
	if err := workspace.RenameProject(editor, item.ID, other.Name, item.Revision); !errors.Is(err, ErrProjectNameTaken) {
		t.Fatalf("duplicate rename: %v", err)
	}
	if err := workspace.RenameProject(editor, item.ID, "新项目名", item.Revision+1); err == nil {
		t.Fatal("stale project rename succeeded")
	}
	if err := workspace.RenameProject(editor, item.ID, "新项目名", item.Revision); err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteProject(editor, item.ID, item.Revision+1); !errors.Is(err, ErrForbidden) {
		t.Fatalf("editor deleted project: %v", err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"preserved-canvas","revision":0,"title":"保留画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "preserved-canvas", item.ID, 1); err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteProject(admin, item.ID, item.Revision+1); err == nil {
		t.Fatal("stale project deletion succeeded")
	}
	asset := model.Asset{ID: "preserved-asset", UserID: group.ID, Title: "保留素材"}
	if err := db.Create(&asset).Error; err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "active-team-task", UserID: group.ID, ProjectID: "preserved-canvas", Status: model.TaskStatusQueued}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteProject(admin, item.ID, item.Revision+2); err == nil {
		t.Fatal("project with active generation was deleted")
	}
	if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Update("status", model.TaskStatusCancelled).Error; err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteProject(admin, item.ID, item.Revision+2); err != nil {
		t.Fatal(err)
	}
	var stored model.CanvasProject
	if err := db.First(&stored, "id = ? AND user_id = ?", "preserved-canvas", group.ID).Error; err != nil || stored.ProjectID != "" || stored.Revision != 3 {
		t.Fatalf("canvas not preserved: %+v %v", stored, err)
	}
	if err := db.First(&asset, "id = ? AND user_id = ?", "preserved-asset", group.ID).Error; err != nil {
		t.Fatalf("asset not preserved: %v", err)
	}
	var count int64
	if err := db.Model(&model.WorkflowInstance{}).Where("project_id = ?", item.ID).Count(&count).Error; err != nil || count != 0 {
		t.Fatalf("project workflow remained: %d %v", count, err)
	}
}

func TestTeamProjectAssignmentConcurrentRevision(t *testing.T) {
	s, db, group, owner := fixture(t)
	_, invite, err := s.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := s.Join(invite, "editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	first, err := workspace.CreateProject(token, "项目一")
	if err != nil {
		t.Fatal(err)
	}
	second, err := workspace.CreateProject(token, "项目二")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(token, json.RawMessage(`{"id":"concurrent-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	var workers sync.WaitGroup
	results := make(chan error, 2)
	for _, id := range []string{first.ID, second.ID} {
		workers.Add(1)
		go func(id string) {
			defer workers.Done()
			_, err := workspace.AssignCanvasProject(token, "concurrent-canvas", id, 1)
			results <- err
		}(id)
	}
	workers.Wait()
	close(results)
	var succeeded, failed int
	for err := range results {
		if err == nil {
			succeeded++
		} else {
			var appErr *kernel.AppError
			if !errors.As(err, &appErr) || appErr.Status != http.StatusConflict {
				t.Fatalf("unexpected concurrent assignment error: %v", err)
			}
			failed++
		}
	}
	if succeeded != 1 || failed != 1 {
		t.Fatalf("succeeded=%d failed=%d", succeeded, failed)
	}
	var current model.CanvasProject
	if err := db.First(&current, "id = ?", "concurrent-canvas").Error; err != nil || current.Revision != 2 || (current.ProjectID != first.ID && current.ProjectID != second.ID) {
		t.Fatalf("concurrent assignment: %+v %v", current, err)
	}
}

func TestTeamCanvasOwnershipPermissionsAndRevision(t *testing.T) {
	s, db, first, owner := fixture(t)
	second, err := s.Create("owner", "另一团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) (string, string) {
		t.Helper()
		_, invite, err := s.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		member, token, err := s.Join(invite, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return member.ID, token
	}
	editorID, editor := join(first.ID, "editor", RoleEditor)
	_, viewer := join(first.ID, "viewer", RoleViewer)
	_, outsider := join(second.ID, "outsider", RoleEditor)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	document := json.RawMessage(`{"id":"team-canvas","revision":0,"title":"团队画布","nodes":[],"connections":[]}`)
	created, err := workspace.CreateCanvas(editor, document)
	if err != nil || created.Revision != 1 {
		t.Fatalf("create: %+v %v", created, err)
	}
	if _, err := workspace.Canvas(viewer, "team-canvas"); err != nil {
		t.Fatalf("viewer read: %v", err)
	}
	if _, err := workspace.Canvas(outsider, "team-canvas"); err == nil {
		t.Fatal("another team read the canvas")
	}
	if revision, err := workspace.CanvasRevision(viewer, "team-canvas"); err != nil || revision != 1 {
		t.Fatalf("viewer revision: %d %v", revision, err)
	}
	if _, err := workspace.CanvasRevision(outsider, "team-canvas"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("another team read canvas revision: %v", err)
	}
	if _, _, err := workspace.CommitCanvas(viewer, "team-canvas", 1, json.RawMessage(`{"title":"viewer edit"}`)); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer edit: %v", err)
	}
	updated, _, err := workspace.CommitCanvas(editor, "team-canvas", 1, json.RawMessage(`{"title":"first edit"}`))
	if err != nil || updated.Revision != 2 {
		t.Fatalf("edit: %+v %v", updated, err)
	}
	if _, _, err := workspace.CommitCanvas(editor, "team-canvas", 1, json.RawMessage(`{"title":"stale edit"}`)); err == nil {
		t.Fatal("stale revision overwrote another edit")
	}
	saved, err := workspace.Canvas(viewer, "team-canvas")
	if err != nil {
		t.Fatal(err)
	}
	var got struct {
		Title string `json:"title"`
	}
	if err := json.Unmarshal(saved, &got); err != nil || got.Title != "first edit" {
		t.Fatalf("saved: %s %v", saved, err)
	}
	asset := json.RawMessage(`{"id":"team-asset","kind":"text","title":"共享素材","coverUrl":"","data":{"content":"示例内容"},"tags":[],"extension":{"number":9007199254740993}}`)
	if _, err := workspace.CreateAsset(editor, asset); err != nil {
		t.Fatalf("create asset: %v", err)
	}
	original, err := workspace.Asset(viewer, "team-asset")
	if err != nil {
		t.Fatalf("viewer asset: %v", err)
	}
	var assetView struct {
		TeamRevision string `json:"teamRevision"`
		Title        string `json:"title"`
		Data         struct {
			Content string `json:"content"`
		} `json:"data"`
	}
	if err := json.Unmarshal(original, &assetView); err != nil || len(assetView.TeamRevision) != 64 {
		t.Fatalf("asset revision: %s %v", original, err)
	}
	if _, err := workspace.Asset(outsider, "team-asset"); err == nil {
		t.Fatal("another team read the asset")
	}
	if _, err := workspace.CreateAsset(viewer, asset); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer created asset: %v", err)
	}
	if _, err := workspace.CreateAsset(editor, asset); err == nil {
		t.Fatal("existing asset was overwritten")
	}
	content := "修改后的角色设定"
	if _, err := workspace.EditAsset(viewer, "team-asset", assetView.TeamRevision, "新名称", &content); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer edited asset: %v", err)
	}
	if _, err := workspace.EditAsset(outsider, "team-asset", assetView.TeamRevision, "新名称", &content); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("another team edited asset: %v", err)
	}
	savedAsset, err := workspace.EditAsset(editor, "team-asset", assetView.TeamRevision, "新名称", &content)
	if err != nil {
		t.Fatalf("edit asset: %v", err)
	}
	if _, err := workspace.EditAsset(editor, "team-asset", assetView.TeamRevision, "旧版本", &content); err == nil {
		t.Fatal("stale asset revision overwrote another edit")
	}
	if err := json.Unmarshal(savedAsset, &assetView); err != nil || assetView.Title != "新名称" || assetView.Data.Content != content {
		t.Fatalf("saved asset: %s %v", savedAsset, err)
	}
	var record model.Asset
	if err := db.First(&record, "id = ?", "team-asset").Error; err != nil || !strings.Contains(record.PayloadJSON, `9007199254740993`) {
		t.Fatalf("asset extension was changed: %s %v", record.PayloadJSON, err)
	}
	results := make(chan error, 2)
	for _, title := range []string{"成员一", "成员二"} {
		go func(title string) {
			_, err := workspace.EditAsset(editor, "team-asset", assetView.TeamRevision, title, &content)
			results <- err
		}(title)
	}
	successes, conflicts := 0, 0
	for range 2 {
		err := <-results
		var conflict *kernel.AppError
		if err == nil {
			successes++
		} else if errors.As(err, &conflict) && conflict.Status == http.StatusConflict {
			conflicts++
		} else {
			t.Fatalf("concurrent asset edit: %v", err)
		}
	}
	if successes != 1 || conflicts != 1 {
		t.Fatalf("concurrent asset edits: %d successes, %d conflicts", successes, conflicts)
	}
	if err := s.UpdateMember(first.ID, editorID, owner, RoleEditor, teamBool(false)); err != nil {
		t.Fatal(err)
	}
	if _, _, err := workspace.CommitCanvas(editor, "team-canvas", 2, json.RawMessage(`{"title":"revoked edit"}`)); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked editor: %v", err)
	}
	if _, err := workspace.CanvasRevision(editor, "team-canvas"); !errors.Is(err, ErrCredentials) {
		t.Fatalf("revoked editor read canvas revision: %v", err)
	}
}

func TestTeamCanvasDeleteProtectsOwnershipAndTasks(t *testing.T) {
	s, db, group, owner := fixture(t)
	other, err := s.Create("owner", "另一个团队")
	if err != nil {
		t.Fatal(err)
	}
	join := func(teamID, name, role string) string {
		t.Helper()
		_, invitation, err := s.Invite(teamID, owner, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := s.Join(invitation, name, name, "a-secure-passphrase")
		if err != nil {
			t.Fatal(err)
		}
		return token
	}
	admin := join(group.ID, "admin", RoleAdmin)
	editor := join(group.ID, "editor", RoleEditor)
	viewer := join(group.ID, "viewer", RoleViewer)
	outsider := join(other.ID, "outsider", RoleAdmin)
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	project, err := workspace.CreateProject(editor, "关联项目")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"delete-canvas","revision":0,"title":"待删除画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := workspace.AssignCanvasProject(editor, "delete-canvas", project.ID, 1); err != nil {
		t.Fatal(err)
	}
	asset := model.Asset{ID: "retained-asset", UserID: group.ID, Title: "保留素材"}
	if err := db.Create(&asset).Error; err != nil {
		t.Fatal(err)
	}
	for _, token := range []string{editor, viewer} {
		if err := workspace.DeleteCanvas(token, "delete-canvas", 2); !errors.Is(err, ErrForbidden) {
			t.Fatalf("non-admin deleted canvas: %v", err)
		}
	}
	if err := workspace.DeleteCanvas(outsider, "delete-canvas", 2); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign team deleted canvas: %v", err)
	}
	var conflict *kernel.AppError
	if err := workspace.DeleteCanvas(admin, "delete-canvas", 1); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("stale deletion: %v", err)
	}
	task := model.Task{ID: "active-canvas-task", UserID: group.ID, ProjectID: "delete-canvas", Status: model.TaskStatusQueued, RouteRun: 1}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteCanvas(admin, "delete-canvas", 2); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("active task did not block deletion: %v", err)
	}
	if err := db.Model(&task).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "unsettled-charge", TeamID: group.ID, MemberID: "member", OperationID: "operation", RequestHash: "fixture", CanvasID: "delete-canvas", NodeID: "node", TaskID: task.ID, RouteRun: 1, Status: "reserved"}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteCanvas(admin, "delete-canvas", 2); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("unsettled task did not block deletion: %v", err)
	}
	if err := db.Model(&charge).Update("status", "settled").Error; err != nil {
		t.Fatal(err)
	}
	var before model.Project
	if err := db.First(&before, "id = ?", project.ID).Error; err != nil {
		t.Fatal(err)
	}
	if err := workspace.DeleteCanvas(admin, "delete-canvas", 2); err != nil {
		t.Fatalf("delete canvas: %v", err)
	}
	if _, err := workspace.Canvas(admin, "delete-canvas"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("canvas remains: %v", err)
	}
	if err := db.First(&task, "id = ?", task.ID).Error; err != nil {
		t.Fatalf("historical task was deleted: %v", err)
	}
	if err := db.First(&asset, "id = ?", asset.ID).Error; err != nil {
		t.Fatalf("team asset was deleted: %v", err)
	}
	var after model.Project
	if err := db.First(&after, "id = ?", project.ID).Error; err != nil || after.Revision != before.Revision+1 {
		t.Fatalf("project revision: %d -> %d, %v", before.Revision, after.Revision, err)
	}
	if _, err := workspace.CreateCanvas(editor, json.RawMessage(`{"id":"delete-race","revision":0,"title":"并发画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	type outcome struct {
		operation string
		err       error
	}
	outcomes := make(chan outcome, 2)
	go func() {
		_, _, err := workspace.CommitCanvas(editor, "delete-race", 1, json.RawMessage(`{"title":"新的画布内容"}`))
		outcomes <- outcome{"save", err}
	}()
	go func() { outcomes <- outcome{"delete", workspace.DeleteCanvas(admin, "delete-race", 1)} }()
	var successful string
	for range 2 {
		result := <-outcomes
		if result.err == nil {
			if successful != "" {
				t.Fatal("concurrent save and deletion both succeeded")
			}
			successful = result.operation
		}
	}
	if successful == "" {
		t.Fatal("neither concurrent operation succeeded")
	}
	remaining, err := workspace.Canvas(admin, "delete-race")
	if successful == "save" && (err != nil || !strings.Contains(string(remaining), "新的画布内容")) {
		t.Fatalf("saved canvas was lost: %s %v", remaining, err)
	}
	if successful == "delete" && !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("deleted canvas remains: %s %v", remaining, err)
	}
}

func TestTeamCanvasProtectsArtCritiqueState(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, invitation, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	_, token, err := service.Join(invitation, "art-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	canvasService := canvas.New(repository.New(db), nil)
	workspace := NewCanvasWorkspace(db, canvasService, nil, nil)
	forged := json.RawMessage(`{"id":"forged-canvas","revision":0,"title":"画布","nodes":[{"id":"art","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"complete","report":{"summary":"伪造"}}}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, forged); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged canvas accepted: %v", err)
	}
	initial := json.RawMessage(`{"id":"art-canvas","revision":0,"title":"画布","nodes":[{"id":"art","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"idle"}}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, initial); err != nil {
		t.Fatal(err)
	}
	completed := json.RawMessage(`{"nodes":[{"id":"art","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"complete","report":{"summary":"服务端结果"}}}}]}`)
	if _, _, err := workspace.CommitCanvas(token, "art-canvas", 1, completed); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("forged result accepted: %v", err)
	}
	if _, _, err := canvasService.CommitUserCanvasDocument(group.ID, "art-canvas", 1, completed); err != nil {
		t.Fatal(err)
	}
	if saved, _, err := workspace.CommitCanvas(token, "art-canvas", 2, completed); err != nil || saved.Revision != 3 {
		t.Fatalf("unchanged legacy result rejected: %+v %v", saved, err)
	}
	tampered := json.RawMessage(`{"nodes":[{"id":"art","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"complete","report":{"summary":"被篡改"}}}}]}`)
	if _, _, err := workspace.CommitCanvas(token, "art-canvas", 3, tampered); !errors.Is(err, ErrGenerationReview) {
		t.Fatalf("changed result accepted: %v", err)
	}
	cleared := json.RawMessage(`{"nodes":[{"id":"art","type":"ai-art-critique","metadata":{"artCritique":{"schemaVersion":1,"status":"idle"}}}]}`)
	if saved, _, err := workspace.CommitCanvas(token, "art-canvas", 3, cleared); err != nil || saved.Revision != 4 {
		t.Fatalf("clearing result rejected: %+v %v", saved, err)
	}
}

func TestTeamCanvasProtectsPendingGenerationBindings(t *testing.T) {
	service, db, group, owner := fixture(t)
	_, invitation, err := service.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := service.Join(invitation, "node-editor", "编辑", "a-secure-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	workspace := NewCanvasWorkspace(db, canvas.New(repository.New(db), nil), nil, nil)
	document := json.RawMessage(`{"id":"protected-canvas","revision":0,"title":"画布","nodes":[{"id":"pending-node","type":"image","title":"图片","metadata":{"taskId":"pending-task","status":"loading"}}],"connections":[]}`)
	if _, err := workspace.CreateCanvas(token, document); err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "pending-task", UserID: group.ID, ProjectID: "protected-canvas", Type: "canvas_image", Status: model.TaskStatusRunning, RouteRun: 1}
	charge := model.TeamGenerationCharge{ID: "pending-charge", TeamID: group.ID, MemberID: member.ID, OperationID: "pending-op", RequestHash: "fixture", CanvasID: "protected-canvas", NodeID: "pending-node", TaskID: task.ID, RouteRun: 1, Status: "reserved"}
	if err := db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	for _, patch := range []json.RawMessage{
		json.RawMessage(`{"nodes":[]}`),
		json.RawMessage(`{"nodes":[{"id":"pending-node","type":"image","metadata":{"taskId":"other-task"}}]}`),
		json.RawMessage(`{"nodes":[{"id":"pending-node","type":"video","metadata":{"taskId":"pending-task"}}]}`),
		json.RawMessage(`{"nodes":[{"id":"pending-node","type":"image","metadata":{"taskId":"pending-task"}},{"id":"pending-node","type":"image","metadata":{"taskId":"pending-task"}}]}`),
	} {
		var conflict *kernel.AppError
		if _, _, err := workspace.CommitCanvas(token, "protected-canvas", 1, patch); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
			t.Fatalf("pending node was changed: %s %v", patch, err)
		}
	}
	var trimmedConflict *kernel.AppError
	if _, _, err := workspace.CommitCanvas(token, " protected-canvas ", 1, json.RawMessage(`{"nodes":[]}`)); !errors.As(err, &trimmedConflict) || trimmedConflict.Status != http.StatusConflict {
		t.Fatalf("padded canvas id bypassed protection: %v", err)
	}
	unchanged := json.RawMessage(`{"title":"新名称","nodes":[{"id":"pending-node","type":"image","title":"图片","metadata":{"taskId":"pending-task","status":"loading"}}]}`)
	if updated, _, err := workspace.CommitCanvas(token, "protected-canvas", 1, unchanged); err != nil || updated.Revision != 2 {
		t.Fatalf("unrelated canvas edit rejected: %+v %v", updated, err)
	}
	if err := db.Model(&charge).Update("status", "settled").Error; err != nil {
		t.Fatal(err)
	}
	var activeConflict *kernel.AppError
	if _, _, err := workspace.CommitCanvas(token, "protected-canvas", 2, json.RawMessage(`{"nodes":[]}`)); !errors.As(err, &activeConflict) || activeConflict.Status != http.StatusConflict {
		t.Fatalf("active node was removed: %v", err)
	}
	if err := db.Model(&charge).Update("status", "reserved").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&task).Update("status", model.TaskStatusFailed).Error; err != nil {
		t.Fatal(err)
	}
	var conflict *kernel.AppError
	if _, _, err := workspace.CommitCanvas(token, "protected-canvas", 2, json.RawMessage(`{"nodes":[]}`)); !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("unsettled node was removed: %v", err)
	}
	if err := db.Model(&charge).Update("status", "refunded").Error; err != nil {
		t.Fatal(err)
	}
	if updated, _, err := workspace.CommitCanvas(token, "protected-canvas", 2, json.RawMessage(`{"nodes":[]}`)); err != nil || updated.Revision != 3 {
		t.Fatalf("completed node could not be removed: %+v %v", updated, err)
	}
	var tasks, charges int64
	if err := db.Model(&model.Task{}).Where("id = ?", task.ID).Count(&tasks).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.TeamGenerationCharge{}).Where("id = ?", charge.ID).Count(&charges).Error; err != nil || tasks != 1 || charges != 1 {
		t.Fatalf("node removal changed task history: tasks=%d charges=%d err=%v", tasks, charges, err)
	}
}

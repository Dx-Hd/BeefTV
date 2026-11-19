package team

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/project"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamCanvasLinkedProjectReadAndStyleCAS(t *testing.T) {
	f := newCanvasCopyFixture(t)
	service := project.New(repository.New(f.db), project.Dependencies{})
	created, err := service.CreateProject(f.teamID, project.CreateProjectRequest{Name: "团队项目"})
	if err != nil {
		t.Fatal(err)
	}
	unit, err := service.CreateProjectUnit(f.teamID, created.ID, project.CreateProjectUnitRequest{Title: "第一章", SourceText: "章节正文"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CreateCanvas(f.editor, json.RawMessage(`{"id":"linked-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.AssignCanvasProject(f.editor, "linked-canvas", created.ID, 1); err != nil {
		t.Fatal(err)
	}
	beforeCanvas, err := f.workspace.CanvasRevision(f.viewer, "linked-canvas")
	if err != nil {
		t.Fatal(err)
	}
	detail, err := f.workspace.CanvasProjectDetail(f.viewer, "linked-canvas", created.ID)
	if err != nil || detail.Project.Name != "团队项目" || len(detail.Units) != 1 || detail.Units[0].ID != unit.ID || detail.Units[0].SourceText != "" {
		t.Fatalf("viewer detail: %+v %v", detail, err)
	}
	chapter, err := f.workspace.CanvasProjectUnit(f.viewer, "linked-canvas", created.ID, unit.ID)
	if err != nil || chapter.SourceText != "章节正文" {
		t.Fatalf("viewer chapter: %+v %v", chapter, err)
	}
	encoded, _ := json.Marshal(detail)
	if strings.Contains(string(encoded), "章节正文") || strings.Contains(string(encoded), `"tasks"`) || strings.Contains(string(encoded), `"defaultImageModel"`) {
		t.Fatalf("detail exposed unrelated fields: %s", encoded)
	}
	if _, err := f.workspace.CanvasProjectDetail(f.outsider, "linked-canvas", created.ID); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign team read detail: %v", err)
	}
	if _, err := f.workspace.CanvasProjectUnit(f.editor, "linked-canvas", created.ID, "not-the-unit"); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign unit read: %v", err)
	}
	if _, err := f.workspace.CanvasProjectDetail(f.viewer, "other-canvas", created.ID); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("unlinked canvas read: %v", err)
	}
	style := `{"schemaVersion":1,"presetId":"fixture","title":"测试画风","description":"fixture","tags":[],"prompt":"fixture","assets":[],"source":"builtin","revision":1,"apiKey":"fixture-secret","coverUrl":"https://fixture.invalid/image?token=fixture-secret"}`
	if _, err := f.workspace.UpdateCanvasProjectStyle(f.viewer, "linked-canvas", created.ID, detail.Project.Revision, "fixture", style); !errors.Is(err, ErrForbidden) {
		t.Fatalf("viewer updated style: %v", err)
	}
	afterCanvas, err := f.workspace.CanvasRevision(f.viewer, "linked-canvas")
	if err != nil || afterCanvas != beforeCanvas {
		t.Fatalf("viewer read mutated canvas: %d -> %d %v", beforeCanvas, afterCanvas, err)
	}
	updated, err := f.workspace.UpdateCanvasProjectStyle(f.editor, "linked-canvas", created.ID, detail.Project.Revision, "fixture", style)
	if err != nil || updated.Revision != detail.Project.Revision+1 || updated.StylePresetID != "fixture" {
		t.Fatalf("style update: %+v %v", updated, err)
	}
	if strings.Contains(updated.StyleProfileJSON, "fixture-secret") || strings.Contains(updated.StyleProfileJSON, "apiKey") {
		t.Fatalf("style exposed private field: %s", updated.StyleProfileJSON)
	}
	_, err = f.workspace.UpdateCanvasProjectStyle(f.editor, "linked-canvas", created.ID, detail.Project.Revision, "fixture", style)
	var conflict *kernel.AppError
	if !errors.As(err, &conflict) || conflict.Status != http.StatusConflict {
		t.Fatalf("stale revision accepted: %v", err)
	}
	if _, err := f.workspace.UpdateCanvasProjectStyle(f.outsider, "linked-canvas", created.ID, updated.Revision, "fixture", style); !errors.Is(err, gorm.ErrRecordNotFound) {
		t.Fatalf("foreign team updated style: %v", err)
	}
}

func TestTeamCanvasLinkedProjectStyleProjection(t *testing.T) {
	raw := `{"schemaVersion":1,"presetId":"fixture","title":"测试画风","description":"","prompt":"风格规范","coverUrl":"https://fixture.invalid/cover?token=secret#fragment","selection":{"world":"urban","token":"secret"},"assets":[{"id":"lora","kind":"lora","provider":"fixture","title":"LoRA","sourceUrl":"https://user:secret@fixture.invalid/model","status":"validated","license":{"source":"https://fixture.invalid/license?token=secret"}},{"id":"reference","kind":"reference","provider":"fixture","title":"参考图","referenceUrls":["/api/resources/personal/file"],"status":"validated"}],"source":"user","revision":1}`
	projected := safeCanvasStyleProfile(raw)
	if strings.Contains(projected, "secret") || strings.Contains(projected, "/api/resources/") {
		t.Fatalf("style leaked private URL or selection: %s", projected)
	}
	var result struct {
		Tags            []string `json:"tags"`
		CoverURL        string   `json:"coverUrl"`
		ExecutionPolicy string   `json:"executionPolicy"`
		Assets          []struct {
			Status string `json:"status"`
		} `json:"assets"`
	}
	if err := json.Unmarshal([]byte(projected), &result); err != nil {
		t.Fatal(err)
	}
	if result.Tags == nil || result.CoverURL != "https://fixture.invalid/cover" || result.ExecutionPolicy != "compatible-fallback" || len(result.Assets) != 2 || result.Assets[0].Status != "unavailable" || result.Assets[1].Status != "unavailable" {
		t.Fatalf("invalid style projection: %s", projected)
	}
	for _, value := range []string{"/api/projects/id", "/nested/../api/resources/id/file", "https://fixture.invalid/api/resources/id/file"} {
		if got := safeCanvasStyleURL(value); got != "" {
			t.Errorf("personal API URL %q returned %q", value, got)
		}
	}
	if got := safeCanvasStyleURL("/api/team/resources/id/file?token=secret"); got != "/api/team/resources/id/file" {
		t.Fatalf("team URL projection: %q", got)
	}
}

func TestTeamCanvasLinkedProjectStyleConcurrentCAS(t *testing.T) {
	f := newCanvasCopyFixture(t)
	service := project.New(repository.New(f.db), project.Dependencies{})
	created, err := service.CreateProject(f.teamID, project.CreateProjectRequest{Name: "并发项目"})
	if err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.CreateCanvas(f.editor, json.RawMessage(`{"id":"cas-canvas","revision":0,"title":"画布","nodes":[],"connections":[]}`)); err != nil {
		t.Fatal(err)
	}
	if _, err := f.workspace.AssignCanvasProject(f.editor, "cas-canvas", created.ID, 1); err != nil {
		t.Fatal(err)
	}
	detail, err := f.workspace.CanvasProjectDetail(f.editor, "cas-canvas", created.ID)
	if err != nil {
		t.Fatal(err)
	}
	start := make(chan struct{})
	results := make(chan error, 2)
	for index := 0; index < 2; index++ {
		go func(index int) {
			<-start
			_, err := f.workspace.UpdateCanvasProjectStyle(f.editor, "cas-canvas", created.ID, detail.Project.Revision, fmt.Sprintf("preset-%d", index), "")
			results <- err
		}(index)
	}
	close(start)
	first, second := <-results, <-results
	if first == nil && second == nil {
		t.Fatal("concurrent stale updates both succeeded")
	}
	if first != nil && second != nil {
		t.Fatalf("neither update succeeded: %v; %v", first, second)
	}
	var saved model.Project
	if err := f.db.First(&saved, "id = ?", created.ID).Error; err != nil || saved.Revision != detail.Project.Revision+1 {
		t.Fatalf("invalid project revision: %+v %v", saved, err)
	}
}

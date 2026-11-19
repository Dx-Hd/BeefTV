package task

import (
	"errors"
	"fmt"
	"strings"
	"sync"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/taskruntime"

	"gorm.io/gorm"
)

type guardedRetryPersist struct {
	repo   *repository.Repository
	before func()
}

func (p guardedRetryPersist) CreateAdmitted(task *model.Task, limit int) error {
	return p.repo.CreateTaskWithActiveLimit(task, limit)
}
func (p guardedRetryPersist) CreateAdmittedWithGuard(task *model.Task, limit int, guard repository.TaskAdmissionGuard) error {
	if p.before != nil {
		p.before()
	}
	return p.repo.CreateTaskWithActiveLimitGuarded(task, limit, guard)
}

type guardedRetryImages struct{}

func (guardedRetryImages) ValidateRetry(*model.Task) error { return nil }
func (guardedRetryImages) ValidateRetryTx(tx *gorm.DB, _ *model.Task) error {
	if !repository.IsAtomicTransaction(tx) {
		return errors.New("not in admission transaction")
	}
	return nil
}

type deniedRetryImages struct{}

func (deniedRetryImages) ValidateRetry(*model.Task) error { return nil }
func (deniedRetryImages) ValidateRetryTx(*gorm.DB, *model.Task) error {
	return errors.New("submission changed before admission")
}

type publicRetryPresenter struct{ identityPresent }

func (publicRetryPresenter) Task(task model.Task) *model.Task { return TaskForOutput(task) }

func retrySQLiteFixture(t *testing.T, before func(*gorm.DB)) (*Service, *gorm.DB, model.Task, CreateRequest) {
	t.Helper()
	var db *gorm.DB
	svc, db, _ := specializedSQLite(t, func(deps *Dependencies, _ *drainRuntime) {
		deps.Catalog = passCatalog{}
		deps.Secrets = passSecrets{}
		deps.Media = allowMedia{}
		deps.Policy = staticPolicy{limit: 8}
		deps.Images = guardedRetryImages{}
		deps.Failures = failClass{}
		deps.TextReplay = flagReplay{}
		deps.Present = publicRetryPresenter{}
	})
	if err := db.AutoMigrate(&model.RouteAttempt{}, &model.ImageSubmission{}, &model.ApiCallLog{}, &model.Result{}, &model.TaskTextDelta{}); err != nil {
		t.Fatal(err)
	}
	seedSQLiteUser(t, db, "owner", "canvas", "", "")
	parent := model.Task{ID: "original", UserID: "owner", ProjectID: "canvas", Type: "canvas_image", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, InputJSON: `{"mode":"image","config":{"apiKey":"encrypted-fixture"},"metadata":{"nodeId":"target"}}`}
	if err := db.Create(&parent).Error; err != nil {
		t.Fatal(err)
	}
	if before != nil {
		svc.deps.Persist = guardedRetryPersist{repo: repository.New(db), before: func() { before(db) }}
	} else {
		svc.deps.Persist = guardedRetryPersist{repo: repository.New(db)}
	}
	request := CreateRequest{Type: parent.Type, ProjectID: parent.ProjectID, Prompt: "retry", Input: map[string]any{"metadata": map[string]any{
		"retryOf": parent.ID, "clientOperationId": "retry:fixture", "retryInputHash": RetryInputHash(parent),
		"retryOutcome": map[string]any{"phase": "failed", "regenerate": "allowed", "reason": "task_failed"},
	}}}
	return svc, db, parent, request
}

func TestRetryAdmissionGuardUsesCurrentOutcomeAndSnapshot(t *testing.T) {
	for _, item := range []struct {
		name   string
		before func(*gorm.DB)
		change func(*CreateRequest)
	}{
		{name: "became successful", before: func(db *gorm.DB) {
			db.Model(&model.Task{}).Where("id = ?", "original").Update("status", model.TaskStatusSucceeded)
		}},
		{name: "became uncertain", before: func(db *gorm.DB) {
			db.Model(&model.Task{}).Where("id = ?", "original").Update("stage", "submission_unknown")
		}},
		{name: "input changed", before: func(db *gorm.DB) {
			db.Model(&model.Task{}).Where("id = ?", "original").Update("input_json", `{"mode":"image","metadata":{"nodeId":"other"}}`)
		}},
		{name: "route changed", before: func(db *gorm.DB) { db.Model(&model.Task{}).Where("id = ?", "original").Update("route_run", 2) }},
		{name: "accepted after inspection", before: func(db *gorm.DB) {
			db.Create(&model.RouteAttempt{ID: "accepted", TaskID: "original", RouteRun: 1, DispatchState: "accepted"})
		}},
		{name: "unreadable delivery evidence", before: func(db *gorm.DB) {
			db.Create(&model.Result{ID: "bad-result", UserID: "owner", TaskID: "original", Kind: ResultKindGenerationOutput, Payload: "{"})
		}},
		{name: "outcome changed", change: func(req *CreateRequest) {
			req.Input["metadata"].(map[string]any)["retryOutcome"] = map[string]any{"phase": "failed", "regenerate": "confirm", "reason": "task_failed"}
		}},
		{name: "input proof changed", change: func(req *CreateRequest) {
			req.Input["metadata"].(map[string]any)["retryInputHash"] = strings.Repeat("0", 64)
		}},
		{name: "wrong canvas", change: func(req *CreateRequest) { req.ProjectID = "" }},
		{name: "wrong type", change: func(req *CreateRequest) { req.Type = "canvas_video" }},
	} {
		t.Run(item.name, func(t *testing.T) {
			svc, db, _, request := retrySQLiteFixture(t, item.before)
			if item.change != nil {
				item.change(&request)
			}
			if _, err := svc.CreateTask("owner", request); err == nil {
				t.Fatal("changed original task admitted a new task")
			}
			if count := countTasks(t, db, "owner"); count != 1 {
				t.Fatalf("inserted a retry: %d tasks", count)
			}
		})
	}
}

func TestRetryAdmissionRequiresGuardAndIsIdempotent(t *testing.T) {
	svc, db, _, request := retrySQLiteFixture(t, nil)
	first, err := svc.CreateTask("owner", request)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", "original").Update("status", model.TaskStatusSucceeded).Error; err != nil {
		t.Fatal(err)
	}
	replay, err := svc.CreateTask("owner", request)
	if err != nil || replay.ID != first.ID || countTasks(t, db, "owner") != 2 {
		t.Fatalf("idempotent replay: %+v %v", replay, err)
	}
	if _, err := svc.CreateTask("other", request); err == nil {
		t.Fatal("another user reused the original task")
	}
	changed := request
	changed.Prompt = "different"
	if _, err := svc.CreateTask("owner", changed); err == nil {
		t.Fatal("same operation ID accepted different request")
	}
	request.Input["metadata"].(map[string]any)["clientOperationId"] = "retry:second"
	if _, err := svc.CreateTask("owner", request); err == nil {
		t.Fatal("a fresh operation used a completed original")
	}
}

func TestRetryAdmissionLegacyAndMissingGuards(t *testing.T) {
	t.Run("legacy retryOf", func(t *testing.T) {
		svc, db, _, request := retrySQLiteFixture(t, nil)
		meta := request.Input["metadata"].(map[string]any)
		delete(meta, "retryOutcome")
		delete(meta, "retryInputHash")
		if _, err := svc.CreateTask("owner", request); err != nil || countTasks(t, db, "owner") != 2 {
			t.Fatalf("legacy retry was not admitted: %v", err)
		}
	})
	t.Run("no transaction image validator", func(t *testing.T) {
		svc, db, _, request := retrySQLiteFixture(t, nil)
		svc.deps.Images = imageGuard{}
		if _, err := svc.CreateTask("owner", request); err == nil || countTasks(t, db, "owner") != 1 {
			t.Fatalf("missing transaction image guard accepted: %v", err)
		}
	})
	t.Run("transaction image validator denies", func(t *testing.T) {
		svc, db, _, request := retrySQLiteFixture(t, nil)
		svc.deps.Images = deniedRetryImages{}
		if _, err := svc.CreateTask("owner", request); err == nil || countTasks(t, db, "owner") != 1 {
			t.Fatalf("transaction image rejection accepted: %v", err)
		}
	})
	t.Run("outcome without hash", func(t *testing.T) {
		svc, db, _, request := retrySQLiteFixture(t, nil)
		delete(request.Input["metadata"].(map[string]any), "retryInputHash")
		if _, err := svc.CreateTask("owner", request); err == nil || countTasks(t, db, "owner") != 1 {
			t.Fatalf("outcome without input hash accepted: %v", err)
		}
	})
	t.Run("direct repository without guard", func(t *testing.T) {
		_, db, _, _ := retrySQLiteFixture(t, nil)
		task := model.Task{ID: "unguarded", UserID: "owner", Type: "canvas_image", Status: model.TaskStatusQueued, InputJSON: `{"metadata":{"retryOf":"original"}}`}
		if err := repository.New(db).CreateTaskWithActiveLimit(&task, 8); !errors.Is(err, repository.ErrTaskRetryGuardRequired) || countTasks(t, db, "owner") != 1 {
			t.Fatalf("unguarded insert: %v", err)
		}
	})
}

func TestRetryAdmissionConfirmationRequiresBoundOutcomeAndInput(t *testing.T) {
	for _, tc := range []struct {
		name  string
		proof bool
	}{
		{name: "legacy retryOf cannot skip confirmation"},
		{name: "matching confirmation snapshot", proof: true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, db, _, request := retrySQLiteFixture(t, nil)
			if err := db.Model(&model.Task{}).Where("id = ?", "original").Update("stage", "").Error; err != nil {
				t.Fatal(err)
			}
			metadata := request.Input["metadata"].(map[string]any)
			if tc.proof {
				metadata["retryOutcome"] = map[string]any{"phase": "failed", "regenerate": "confirm", "reason": "task_failed"}
			} else {
				delete(metadata, "retryOutcome")
				delete(metadata, "retryInputHash")
			}
			_, err := svc.CreateTask("owner", request)
			if (err == nil) != tc.proof {
				t.Fatalf("confirmation proof=%t: %v", tc.proof, err)
			}
		})
	}
}

func TestRetryAdmissionConcurrentSameOperation(t *testing.T) {
	svc, db, _, request := retrySQLiteFixture(t, nil)
	var wg sync.WaitGroup
	var tasks [2]*model.Task
	var errs [2]error
	for i := range tasks {
		wg.Add(1)
		go func(index int) { defer wg.Done(); tasks[index], errs[index] = svc.CreateTask("owner", request) }(i)
	}
	wg.Wait()
	if errs[0] != nil || errs[1] != nil || tasks[0].ID != tasks[1].ID || countTasks(t, db, "owner") != 2 {
		t.Fatalf("concurrent admission: tasks=%v/%v errors=%v/%v", tasks[0], tasks[1], errs[0], errs[1])
	}
}

func TestRetryInputHashUsesStoredBytesBeforeRedaction(t *testing.T) {
	svc, db, parent, request := retrySQLiteFixture(t, nil)
	got, err := svc.Get("owner", parent.ID)
	if err != nil || got.RetryInputHash != RetryInputHash(parent) || strings.Contains(got.InputJSON, "encrypted-fixture") {
		t.Fatalf("projected snapshot: hash=%s input=%s err=%v", got.RetryInputHash, got.InputJSON, err)
	}
	again, err := svc.Get("owner", parent.ID)
	if err != nil || again.RetryInputHash != got.RetryInputHash {
		t.Fatalf("unchanged input hash changed: %v", err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", parent.ID).Update("input_json", fmt.Sprintf(`{"mode":"image","metadata":{"nodeId":%q}}`, "changed")).Error; err != nil {
		t.Fatal(err)
	}
	if _, err := svc.CreateTask("owner", request); err == nil {
		t.Fatal("stale input hash admitted a new task")
	}
}

func TestRetryInputHashRejectsPriorRouteChange(t *testing.T) {
	svc, db, parent, request := retrySQLiteFixture(t, nil)
	before, err := svc.Get("owner", parent.ID)
	if err != nil {
		t.Fatal(err)
	}
	if err := db.Model(&model.Task{}).Where("id = ?", parent.ID).Update("route_run", parent.RouteRun+1).Error; err != nil {
		t.Fatal(err)
	}
	after, err := svc.Get("owner", parent.ID)
	if err != nil || before.InputJSON != after.InputJSON || before.RetryInputHash == after.RetryInputHash {
		t.Fatalf("route change was not reflected in proof: %v", err)
	}
	if _, err := svc.CreateTask("owner", request); err == nil {
		t.Fatal("a proof from an earlier route was accepted")
	}
}

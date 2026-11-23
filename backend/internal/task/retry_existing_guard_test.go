package task

import (
	"fmt"
	"sync"
	"testing"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type retryHookStore struct {
	Store
	guarded RetryGuardStore
	before  func()
}

func (s retryHookStore) RetryWithGuard(userID string, task *model.Task, limit int, expected *string, guard repository.TaskAdmissionGuard) (*model.Task, error) {
	if s.before != nil {
		s.before()
	}
	return s.guarded.RetryWithGuard(userID, task, limit, expected, guard)
}

func withRetryHook(svc *Service, before func()) {
	svc.store = retryHookStore{Store: svc.store, guarded: svc.store.(RetryGuardStore), before: before}
}

func TestExistingRetryRechecksEvidenceInsideWriteTransaction(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(*gorm.DB) error
	}{
		{"accepted after precheck", func(db *gorm.DB) error {
			return db.Create(&model.RouteAttempt{ID: "accepted", TaskID: "original", RouteRun: 1, DispatchState: "accepted"}).Error
		}},
		{"provider receipt after precheck", func(db *gorm.DB) error {
			return db.Create(&model.ApiCallLog{ID: "receipt", UserID: "owner", TaskID: "original", Capability: "image", RequestKind: "create", Method: "POST"}).Error
		}},
		{"settlement after precheck", func(db *gorm.DB) error {
			return db.Model(&model.Task{}).Where("id = ?", "original").Update("beef_billing_state", "settled").Error
		}},
		{"result after precheck", func(db *gorm.DB) error {
			return db.Create(&model.Result{ID: "result", UserID: "owner", TaskID: "original", Kind: ResultKindGenerationOutput, Payload: `{"mediaType":"image","providerArtifactRef":"https://example.invalid/result"}`}).Error
		}},
		{"unreadable result after precheck", func(db *gorm.DB) error {
			return db.Create(&model.Result{ID: "result", UserID: "owner", TaskID: "original", Kind: ResultKindGenerationOutput, Payload: "{"}).Error
		}},
		{"route changed after precheck", func(db *gorm.DB) error {
			return db.Model(&model.Task{}).Where("id = ?", "original").Update("route_run", 2).Error
		}},
		{"input changed after precheck", func(db *gorm.DB) error {
			return db.Model(&model.Task{}).Where("id = ?", "original").Update("input_json", `{"mode":"image","prompt":"changed"}`).Error
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, db, _, _ := retrySQLiteFixture(t, nil)
			withRetryHook(svc, func() {
				if err := tc.change(db); err != nil {
					t.Fatal(err)
				}
			})
			if _, err := svc.Retry("owner", "original"); err == nil {
				t.Fatal("changed evidence admitted a retry")
			}
			var stored model.Task
			if err := db.First(&stored, "id = ?", "original").Error; err != nil || stored.Status != model.TaskStatusFailed {
				t.Fatalf("original was requeued: %+v %v", stored, err)
			}
		})
	}
}

func TestExistingRetryRequiresSafeCurrentOutcome(t *testing.T) {
	for _, tc := range []struct {
		name    string
		updates map[string]any
	}{
		{"retrievable provider task", map[string]any{"provider_request_id": "provider-job"}},
		{"unproven submission requires confirmation", map[string]any{"stage": ""}},
		{"settlement pending", map[string]any{"beef_billing_state": "reserved"}},
		{"unknown settlement", map[string]any{"beef_billing_state": "pending"}},
		{"conflicting settlement", map[string]any{"beef_billing_state": "settled", "beef_usage_state": "failed"}},
		{"settled unrecoverable requires confirmation", map[string]any{"beef_billing_state": "settled", "recovery_outcome": RecoveryUnrecoverable}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, db, _, _ := retrySQLiteFixture(t, nil)
			if err := db.Model(&model.Task{}).Where("id = ?", "original").Updates(tc.updates).Error; err != nil {
				t.Fatal(err)
			}
			if _, err := svc.Retry("owner", "original"); err == nil {
				t.Fatal("unsafe original task was requeued")
			}
			var stored model.Task
			if err := db.First(&stored, "id = ?", "original").Error; err != nil || stored.Status != model.TaskStatusFailed || stored.RouteRun != 1 {
				t.Fatalf("unsafe retry changed task: %+v %v", stored, err)
			}
		})
	}
}

func TestExistingRetryRechecksPostWithoutProviderID(t *testing.T) {
	for _, tc := range []struct{ mode, kind string }{{"video", "create"}, {"audio", ""}, {"text", "create"}} {
		t.Run(tc.mode, func(t *testing.T) {
			svc, db, parent, _ := retrySQLiteFixture(t, nil)
			if err := db.Model(&model.Task{}).Where("id = ?", parent.ID).Update("type", "canvas_"+tc.mode).Error; err != nil {
				t.Fatal(err)
			}
			withRetryHook(svc, func() {
				row := model.ApiCallLog{ID: "create-post", UserID: "owner", TaskID: parent.ID, Capability: tc.mode, RequestKind: tc.kind, Method: "POST"}
				if err := db.Create(&row).Error; err != nil {
					t.Fatal(err)
				}
			})
			if _, err := svc.Retry("owner", parent.ID); err == nil {
				t.Fatal("create POST without a provider ID was retried")
			}
			var stored model.Task
			if err := db.First(&stored, "id = ?", parent.ID).Error; err != nil || stored.Status != model.TaskStatusFailed || stored.RouteRun != parent.RouteRun {
				t.Fatalf("retry mutated original: %+v %v", stored, err)
			}
		})
	}
}

func TestExistingRetryConcurrentOnlyOneRequeues(t *testing.T) {
	svc, db, parent, _ := retrySQLiteFixture(t, nil)
	ready := make(chan struct{}, 2)
	release := make(chan struct{})
	withRetryHook(svc, func() { ready <- struct{}{}; <-release })
	var wg sync.WaitGroup
	var tasks [2]*model.Task
	var errs [2]error
	for i := range tasks {
		wg.Add(1)
		go func(i int) { defer wg.Done(); tasks[i], errs[i] = svc.Retry("owner", parent.ID) }(i)
	}
	<-ready
	<-ready
	close(release)
	wg.Wait()
	if (errs[0] == nil) == (errs[1] == nil) {
		t.Fatalf("expected one requeue: %v %v", errs[0], errs[1])
	}
	var stored model.Task
	if err := db.First(&stored, "id = ?", parent.ID).Error; err != nil {
		t.Fatal(err)
	}
	if stored.Status != model.TaskStatusQueued || stored.RouteRun != parent.RouteRun+1 || stored.InputJSON != parent.InputJSON || countTasks(t, db, "owner") != 1 {
		t.Fatalf("retry did not preserve task identity and request: status=%s routeRun=%d", stored.Status, stored.RouteRun)
	}
}

type changedRetryCatalog struct {
	passCatalog
	change func(*model.Task)
}

func (c changedRetryCatalog) PrepareRetry(task *model.Task, _ map[string]any) error {
	c.change(task)
	return nil
}

func TestExistingRetryNeverSilentlyChangesRequestOrRoute(t *testing.T) {
	for _, tc := range []struct {
		name   string
		change func(*model.Task)
	}{
		{"route", func(task *model.Task) { task.RouteID = "different" }},
		{"request", func(task *model.Task) { task.InputJSON = `{"mode":"image","prompt":"different"}` }},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, db, parent, _ := retrySQLiteFixture(t, nil)
			svc.deps.Catalog = changedRetryCatalog{change: tc.change}
			if _, err := svc.Retry("owner", parent.ID); err == nil {
				t.Fatal("changed retry request was accepted")
			}
			var stored model.Task
			if err := db.First(&stored, "id = ?", parent.ID).Error; err != nil || stored.InputJSON != parent.InputJSON || stored.RouteRun != parent.RouteRun || stored.Status != parent.Status {
				t.Fatalf("changed task persisted: %v", err)
			}
		})
	}
}

func TestExistingRetryMissingGuardFailsClosed(t *testing.T) {
	svc, db, parent, _ := retrySQLiteFixture(t, nil)
	svc.store = struct{ Store }{svc.store}
	if _, err := svc.Retry("owner", parent.ID); err == nil {
		t.Fatal("missing transactional retry guard admitted task")
	}
	if _, err := repository.New(db).RetryTaskGuarded("owner", &parent, 8, nil, nil); err != repository.ErrTaskRetryGuardRequired {
		t.Fatal(fmt.Errorf("unguarded repository retry: %w", err))
	}
}

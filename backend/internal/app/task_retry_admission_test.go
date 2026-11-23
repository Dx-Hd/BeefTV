package app

import (
	"encoding/json"
	"testing"

	"infinite-canvas/backend/internal/mediaattempt"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/taskruntime"

	"gorm.io/gorm"
)

func TestImageRetryTransactionGuardRetainsSubmissionFence(t *testing.T) {
	s, db, task, row, _ := imageSubmissionFixture(t, false)
	guard := mediaattempt.RetryValidator{Service: s.mediaAttempts()}
	if err := guard.ValidateRetryTx(db, &task); err == nil {
		t.Fatal("image validation accepted a non-transactional connection")
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return guard.ValidateRetryTx(tx, &task) }); err == nil {
		t.Fatal("uncertain submission allowed a new attempt")
	}
	if err := db.Model(&model.RouteAttempt{}).Where("id = ?", row.AttemptID).Update("dispatch_state", "rejected_no_job").Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return guard.ValidateRetryTx(tx, &task) }); err != nil {
		t.Fatalf("definite no-job rejection was blocked: %v", err)
	}
	if err := db.Model(&model.ImageSubmission{}).Where("attempt_id = ?", row.AttemptID).Update("response_accepted", true).Error; err != nil {
		t.Fatal(err)
	}
	if err := db.Transaction(func(tx *gorm.DB) error { return guard.ValidateRetryTx(tx, &task) }); err == nil {
		t.Fatal("accepted image submission allowed a new attempt")
	}
}

func TestPersonalRetryAdmissionUsesProductionTransaction(t *testing.T) {
	s, db, _, _ := creationTestService(t)
	parent := model.Task{ID: "original-text", UserID: "user", Type: "canvas_text", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, InputJSON: `{"mode":"text","config":{"apiKey":"encrypted-fixture"},"metadata":{"nodeId":"target"}}`}
	if err := db.Create(&parent).Error; err != nil {
		t.Fatal(err)
	}
	detail, err := s.TaskService().Get("user", parent.ID)
	if err != nil || detail.RetryInputHash == "" || detail.Outcome == nil {
		t.Fatalf("task detail missing retry proof: %v", err)
	}
	req := creationTextRequest()
	req.Input["metadata"] = map[string]any{"retryOf": parent.ID, "retryInputHash": detail.RetryInputHash, "retryOutcome": map[string]any{"phase": detail.Outcome.Phase, "regenerate": detail.Outcome.Regenerate, "reason": detail.Outcome.Reason}, "clientOperationId": "retry:production"}
	created, err := s.CreateTask("user", req)
	if err != nil {
		t.Fatal(err)
	}
	replayed, err := s.CreateTask("user", req)
	if err != nil || replayed.ID != created.ID {
		t.Fatalf("production replay: %+v %v", replayed, err)
	}
	encoded, _ := json.Marshal(detail)
	var public map[string]any
	if json.Unmarshal(encoded, &public) != nil || public["retryInputHash"] != detail.RetryInputHash {
		t.Fatal("task response omitted the stored input hash")
	}
}

func TestCreationRetryUsesTransactionGuard(t *testing.T) {
	for _, changed := range []bool{false, true} {
		t.Run(map[bool]string{false: "valid", true: "original completed"}[changed], func(t *testing.T) {
			s, db, runID, guard := creationTestService(t)
			parent := model.Task{ID: "creation-original", UserID: "user", Type: "canvas_text", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, RouteRun: 1, InputJSON: `{"mode":"text","metadata":{"nodeId":"target"}}`}
			if err := db.Create(&parent).Error; err != nil {
				t.Fatal(err)
			}
			request := creationTextRequest()
			request.Input["metadata"] = map[string]any{"retryOf": parent.ID}
			item, err := s.PrepareCreationSubmission("user", runID, CreationRequest{CreationGuard: guard, ItemKey: "retry", Request: request})
			if err != nil {
				t.Fatal(err)
			}
			if _, err := s.ApproveCreationSubmissions("user", runID, CreationRequest{CreationGuard: guard, SubmissionIDs: []string{item.ID}}); err != nil {
				t.Fatal(err)
			}
			if changed {
				if err := db.Model(&parent).Update("status", model.TaskStatusSucceeded).Error; err != nil {
					t.Fatal(err)
				}
			}
			_, err = s.ExecuteCreationSubmission("user", runID, CreationRequest{CreationGuard: guard, SubmissionID: item.ID})
			if (err != nil) != changed {
				t.Fatalf("retry admission changed=%t: %v", changed, err)
			}
			var count int64
			if err := db.Model(&model.Task{}).Where("user_id = ?", "user").Count(&count).Error; err != nil || count != map[bool]int64{false: 2, true: 1}[changed] {
				t.Fatalf("unexpected task count: %d %v", count, err)
			}
		})
	}
}

func TestCharacterRetryGuardComparesDecryptedStoredRequests(t *testing.T) {
	s, db, _, _ := creationTestService(t)
	makeInput := func(retry bool) string {
		input := map[string]any{
			"mode": "text", "prompt": "original", "config": map[string]any{"model": "fixture", "apiKey": "fixture-only-secret"},
			"metadata": map[string]any{"resolvedCharacterVersions": []any{map[string]any{"assetId": "role", "versionId": "v1"}}},
		}
		if retry {
			input["metadata"].(map[string]any)["retryOf"] = "character-original"
		}
		if err := s.protectTaskSecrets(input); err != nil {
			t.Fatal(err)
		}
		encoded, err := json.Marshal(input)
		if err != nil {
			t.Fatal(err)
		}
		return string(encoded)
	}
	original := model.Task{ID: "character-original", UserID: "user", Type: "canvas_text", Status: model.TaskStatusFailed, Stage: taskruntime.StageRequestNotSent, Prompt: "original", Model: "fixture", InputJSON: makeInput(false)}
	if err := db.Create(&original).Error; err != nil {
		t.Fatal(err)
	}
	child := model.Task{ID: "character-child", UserID: original.UserID, Type: original.Type, Prompt: original.Prompt, Model: original.Model, InputJSON: makeInput(true)}
	if err := db.Transaction(func(tx *gorm.DB) error { return s.taskDomain().RetryAdmissionGuard()(tx, &child) }); err != nil {
		t.Fatalf("same character request with separately protected credentials was rejected: %v", err)
	}
}

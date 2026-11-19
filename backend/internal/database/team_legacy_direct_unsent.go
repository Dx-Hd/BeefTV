package database

import (
	"encoding/json"
	"strings"
	"time"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

type legacyDirectUnsentCandidate struct {
	AttemptID          string
	TaskID             string
	TeamID             string
	Kind               string
	TaskType           string
	DiagnosticJSON     string
	AttemptStartedAt   time.Time
	AttemptCompletedAt *time.Time
	TaskStartedAt      *time.Time
	TaskCompletedAt    *time.Time
}

// A single initial execution can bind the one create log and diagnostic to its
// sole route attempt. Incomplete or previously resumed executions stay unknown.
func markLegacyDirectProvenUnsent(tx *gorm.DB) error {
	var candidates []legacyDirectUnsentCandidate
	if err := tx.Raw(`SELECT a.id AS attempt_id, t.id AS task_id, t.user_id AS team_id,
		c.kind, t.type AS task_type, COALESCE(t.failure_diagnostics, '') AS diagnostic_json,
		a.started_at AS attempt_started_at, a.completed_at AS attempt_completed_at,
		t.started_at AS task_started_at, t.completed_at AS task_completed_at
		FROM dxtv_team_generation_charges c
		JOIN tasks t ON t.id = c.task_id AND t.user_id = c.team_id AND COALESCE(t.route_run, 0) = c.route_run
		JOIN route_attempts a ON a.task_id = t.id AND COALESCE(a.route_run, 0) = COALESCE(t.route_run, 0)
		WHERE c.status = 'reserved' AND c.kind IN ('image', 'audio', 'video')
		  AND t.status = 'failed' AND t.error_code = 'request_not_sent' AND t.attempts = 1 AND COALESCE(t.route_run, 0) = 0
		  AND a.attempt_number = 1 AND a.dispatch_state IN ('submission_unknown', 'not_sent', 'rejected_no_job')
		  AND COALESCE(a.provider_request_id, '') = '' AND COALESCE(t.provider_request_id, '') = '' AND COALESCE(t.image_job_id, '') = ''
		  AND NOT EXISTS (SELECT 1 FROM route_attempts other WHERE other.task_id = t.id AND other.id <> a.id)
		  AND NOT EXISTS (SELECT 1 FROM image_submissions s WHERE s.task_id = t.id AND s.user_id = t.user_id
		      AND (s.attempt_id <> a.id OR COALESCE(s.send_count, 0) <> 0 OR COALESCE(s.response_accepted, 0) <> 0))`).Scan(&candidates).Error; err != nil {
		return err
	}
	for _, candidate := range candidates {
		var diagnostic model.TaskFailureDiagnostics
		if json.Unmarshal([]byte(candidate.DiagnosticJSON), &diagnostic) != nil || diagnostic.ExecutionResult != "failed" || diagnostic.OmittedRequests != 0 || diagnostic.ProviderTaskID != "" || diagnostic.HTTPStatus != 0 {
			continue
		}
		var event *model.TaskRequestEvidence
		for i := range diagnostic.Requests {
			entry := &diagnostic.Requests[i]
			if entry.Method != "POST" {
				continue
			}
			if event != nil || !legacyDirectOperation(candidate.Kind, candidate.TaskType, entry.Operation) {
				event = nil
				break
			}
			event = entry
		}
		if event == nil || event.Dispatched || event.Outcome != "not_dispatched" || event.HTTPStatus != 0 || event.RequestID != "" || event.ProviderCode != "" {
			continue
		}
		if event.TransportPhase != "dns" && event.TransportPhase != "connect" && event.TransportPhase != "tls" {
			continue
		}
		started, err := time.Parse(time.RFC3339Nano, event.StartedAt)
		if err != nil || candidate.TaskStartedAt == nil || candidate.TaskCompletedAt == nil || candidate.AttemptCompletedAt == nil || candidate.AttemptStartedAt.IsZero() || started.Before(*candidate.TaskStartedAt) || started.Before(candidate.AttemptStartedAt) || started.After(*candidate.AttemptCompletedAt) || started.After(*candidate.TaskCompletedAt) {
			continue
		}
		var logs []struct {
			Path              string
			Status            model.ApiCallStatus
			StatusCode        int
			ProviderRequestID string
			StartedAt         time.Time
			CreatedAt         time.Time
		}
		if err := tx.Model(&model.ApiCallLog{}).Select("path", "status", "status_code", "provider_request_id", "started_at", "created_at").
			Where("task_id = ? AND user_id = ? AND request_kind = ? AND method = ?", candidate.TaskID, candidate.TeamID, "create", "POST").Limit(2).Find(&logs).Error; err != nil {
			return err
		}
		if len(logs) != 1 || logs[0].Status != model.ApiCallStatusFailed || logs[0].StatusCode != 0 || logs[0].ProviderRequestID != "" || !legacyDirectPath(candidate.Kind, event.Operation, logs[0].Path) || logs[0].StartedAt.IsZero() || logs[0].CreatedAt.Before(started) || logs[0].CreatedAt.After(*candidate.TaskCompletedAt) || logs[0].StartedAt.Before(candidate.AttemptStartedAt) || logs[0].StartedAt.After(*candidate.AttemptCompletedAt) {
			continue
		}
		// API logs reconstruct their start from a millisecond duration, so the
		// match is bounded rather than comparing timestamps for exact equality.
		if delta := logs[0].StartedAt.Sub(started); delta < -2*time.Second || delta > 2*time.Second {
			continue
		}
		result := tx.Model(&model.ImageSubmission{}).Where("attempt_id = ? AND task_id = ? AND user_id = ? AND COALESCE(send_count, 0) = 0 AND COALESCE(response_accepted, 0) = 0", candidate.AttemptID, candidate.TaskID, candidate.TeamID).Update("team_send_state", model.TeamSendNotSent)
		if result.Error != nil {
			return result.Error
		}
		if result.RowsAffected == 0 {
			row := model.ImageSubmission{AttemptID: candidate.AttemptID, TaskID: candidate.TaskID, UserID: candidate.TeamID, SendCount: 1, TeamSendState: model.TeamSendNotSent, CreatedAt: candidate.AttemptStartedAt}
			if err := tx.Create(&row).Error; err != nil {
				return err
			}
		}
	}
	return nil
}

func legacyDirectOperation(kind, taskType, operation string) bool {
	switch kind {
	case "image":
		return taskType == "canvas_image" && (operation == "image_generate" || operation == "image_edit")
	case "audio", "video":
		return taskType == "canvas_"+kind && operation == "submit"
	}
	return false
}

func legacyDirectPath(kind, operation, path string) bool {
	switch {
	case kind == "image" && operation == "image_generate":
		return strings.HasSuffix(path, "/images/generations")
	case kind == "image" && operation == "image_edit":
		return strings.HasSuffix(path, "/images/edits")
	case kind == "audio":
		return strings.HasSuffix(path, "/audio/speech")
	case kind == "video":
		return strings.HasSuffix(path, "/video/generations")
	}
	return false
}

package database

import (
	"infinite-canvas/backend/internal/mediaevidence"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

const legacyTeamCreateReceipt = `EXISTS (SELECT 1 FROM api_call_logs WHERE api_call_logs.task_id = t.id AND api_call_logs.user_id = t.user_id
	AND api_call_logs.request_kind = 'create' AND api_call_logs.method = 'POST' AND ` + mediaevidence.CreatePathSQL + `)`

// Recover conservative send evidence for reserved legacy team media.
func markLegacyTeamSendsUncertain(tx *gorm.DB) error {
	// Older supported workspaces can have a v1 ledger without these later
	// evidence tables. Create only missing tables; missing history stays unknown.
	for _, table := range []any{&model.RouteAttempt{}, &model.ApiCallLog{}} {
		if !tx.Migrator().HasTable(table) {
			if err := tx.Migrator().CreateTable(table); err != nil {
				return err
			}
		}
	}
	if err := tx.Exec(`UPDATE image_submissions SET team_send_state = 'uncertain'
		WHERE (send_count > 0 OR response_accepted = 1) AND EXISTS (
			SELECT 1 FROM dxtv_team_generation_charges c
			WHERE c.task_id = image_submissions.task_id AND c.team_id = image_submissions.user_id AND c.status = 'reserved'
		)`).Error; err != nil {
		return err
	}
	if err := markLegacyDirectProvenUnsent(tx); err != nil {
		return err
	}
	// A zero-send frozen row only proves that particular row was not sent; it
	// cannot erase another attempt or an unbound creation receipt in the run.
	if err := tx.Exec(`UPDATE image_submissions SET team_send_state = 'uncertain'
		WHERE COALESCE(send_count, 0) = 0 AND COALESCE(response_accepted, 0) = 0 AND team_send_state <> 'not_sent'
		  AND EXISTS (SELECT 1 FROM dxtv_team_generation_charges c
		    JOIN tasks t ON t.id = c.task_id AND t.user_id = c.team_id AND COALESCE(t.route_run, 0) = c.route_run
		    JOIN route_attempts a ON a.id = image_submissions.attempt_id AND a.task_id = t.id AND COALESCE(a.route_run, 0) = c.route_run
		    WHERE c.status = 'reserved' AND c.kind IN ('image', 'audio', 'video')
		      AND image_submissions.task_id = t.id AND image_submissions.user_id = t.user_id
		      AND (a.dispatch_state = 'accepted' OR COALESCE(a.provider_request_id, '') <> ''
		        OR COALESCE(t.provider_request_id, '') <> '' OR COALESCE(t.image_job_id, '') <> ''
		        OR EXISTS (SELECT 1 FROM route_attempts other WHERE other.task_id = t.id AND COALESCE(other.route_run, 0) = c.route_run
		          AND other.id <> a.id AND (other.dispatch_state IN ('submission_unknown', 'accepted') OR COALESCE(other.provider_request_id, '') <> ''))
		        OR ` + legacyTeamCreateReceipt + `))`).Error; err != nil {
		return err
	}
	// Direct legacy requests had route attempts but no frozen submission row.
	// Keep an empty, non-replayable marker whenever creation may have happened.
	if err := tx.Exec(`INSERT INTO image_submissions
		(attempt_id, task_id, user_id, request_cipher, send_count, response_accepted, team_send_state, created_at)
		SELECT a.id, t.id, t.user_id, '', 0, 0, 'uncertain', a.started_at
		FROM dxtv_team_generation_charges c
		JOIN tasks t ON t.id = c.task_id AND t.user_id = c.team_id AND COALESCE(t.route_run, 0) = c.route_run
		JOIN route_attempts a ON a.task_id = t.id AND COALESCE(a.route_run, 0) = c.route_run
		WHERE c.status = 'reserved' AND c.kind IN ('image', 'audio', 'video')
		  AND NOT EXISTS (SELECT 1 FROM image_submissions s WHERE s.attempt_id = a.id)
		  AND (a.dispatch_state IN ('submission_unknown', 'accepted') OR COALESCE(a.provider_request_id, '') <> ''
		       OR COALESCE(t.provider_request_id, '') <> '' OR COALESCE(t.image_job_id, '') <> ''
		       OR ` + legacyTeamCreateReceipt + `)`).Error; err != nil {
		return err
	}
	// A started legacy task with no surviving route cannot prove it stayed local.
	return tx.Exec(`INSERT INTO image_submissions
		(attempt_id, task_id, user_id, request_cipher, send_count, response_accepted, team_send_state, created_at)
		SELECT 'legacy-team-' || c.id, t.id, t.user_id, '', 0, 0, 'uncertain', CURRENT_TIMESTAMP
		FROM dxtv_team_generation_charges c
		JOIN tasks t ON t.id = c.task_id AND t.user_id = c.team_id AND COALESCE(t.route_run, 0) = c.route_run
		WHERE c.status = 'reserved' AND c.kind IN ('image', 'audio', 'video')
		  AND (t.started_at IS NOT NULL OR t.attempts > 0 OR COALESCE(t.provider_request_id, '') <> '' OR COALESCE(t.image_job_id, '') <> '' OR ` + legacyTeamCreateReceipt + `)
		  AND NOT EXISTS (SELECT 1 FROM route_attempts a WHERE a.task_id = t.id AND COALESCE(a.route_run, 0) = c.route_run)
		  AND NOT EXISTS (SELECT 1 FROM image_submissions s LEFT JOIN route_attempts a ON a.id = s.attempt_id
		      WHERE s.task_id = t.id AND s.user_id = t.user_id AND a.id IS NULL AND s.team_send_state = 'uncertain')`).Error
}

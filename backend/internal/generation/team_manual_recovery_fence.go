package generation

import (
	"errors"
	"time"

	"gorm.io/gorm"

	"infinite-canvas/backend/internal/model"
)

// ValidateTeamManualRecoverySendTx rechecks the actor immediately before an
// idempotent replay of a previously confirmed team operation.
func ValidateTeamManualRecoverySendTx(tx *gorm.DB, charge model.TeamGenerationCharge, memberID, sessionHash string) error {
	denied := SubmissionUnknownError{Cause: errors.New("团队成员授权已变化")}
	if memberID == "" || sessionHash == "" {
		return denied
	}
	var session model.TeamSession
	if err := tx.Where("secret_hash = ? AND member_id = ? AND expires_at > ?", sessionHash, memberID, time.Now().UTC()).First(&session).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	var member model.TeamMember
	if err := tx.Where("id = ? AND team_id = ? AND active = ?", memberID, charge.TeamID, true).First(&member).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	if member.Role != "admin" && (member.Role != "editor" || member.ID != charge.MemberID) {
		return denied
	}
	return nil
}

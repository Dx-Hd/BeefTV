package team

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

func teamTextSourcePrompt(metadata map[string]any) string {
	return storyboardText(metadata, "composerContent", "prompt")
}

// ValidateTeamTextReferenceSendTx runs under the points lock in the send claim.
// The task admission itself advances the canvas revision. Bind the proof to the
// original quote revision while rebuilding it from the current saved sources.
func (g *Generation) ValidateTeamTextReferenceSendTx(ctx context.Context, tx *gorm.DB, charge model.TeamGenerationCharge, task model.Task, operationKey string) error {
	if ctx == nil || g == nil || g.binder == nil || tx == nil || tx.Statement == nil {
		return ErrGenerationChanged
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	expectedKey := fmt.Sprintf("team-text:%x", sha256.Sum256([]byte(charge.TeamID+"\x00"+charge.OperationID)))
	if charge.ID == "" || charge.TeamID == "" || charge.MemberID == "" || charge.TaskID == "" || charge.OperationID == "" || charge.CanvasID == "" || charge.NodeID == "" || charge.Kind != "text" || charge.Status != "reserved" || operationKey != expectedKey || (len(charge.MediaReferenceSnapshot) != 0 && len(charge.MediaReferenceSnapshot) != 64) || charge.CanvasRevision < 1 || task.ID != charge.TaskID || task.UserID != charge.TeamID || task.Type != "canvas_text" || task.ProjectID != charge.CanvasID || task.RouteRun != charge.RouteRun || task.Status != model.TaskStatusRunning || task.ClientOperationID == nil || *task.ClientOperationID != operationKey {
		return ErrGenerationChanged
	}
	if _, ok := tx.Statement.ConnPool.(gorm.TxCommitter); !ok {
		return ErrGenerationChanged
	}
	var member model.TeamMember
	if err := tx.Where("id = ? AND team_id = ? AND active = ? AND role IN ?", charge.MemberID, charge.TeamID, true, []string{RoleAdmin, RoleEditor}).First(&member).Error; err != nil {
		return err
	}
	domain := g.binder.BindDomain(tx)
	raw, err := domain.UserCanvasProject(charge.TeamID, charge.CanvasID)
	if err != nil {
		return err
	}
	var doc textGenerationDocument
	if json.Unmarshal(raw, &doc) != nil || doc.Revision <= charge.CanvasRevision {
		return ErrGenerationChanged
	}
	var source string
	for _, node := range doc.Nodes {
		if node.ID == charge.NodeID && node.Type == "text" && node.Metadata["taskId"] == task.ID && node.Metadata["taskClientOperationId"] == operationKey {
			source = teamTextSourcePrompt(node.Metadata)
			break
		}
	}
	if source == "" {
		return ErrGenerationChanged
	}
	doc.Revision = charge.CanvasRevision
	prompt, proof, err := resolveTextGenerationReferences(tx, domain, member, doc, charge.CanvasID, charge.NodeID, source)
	if err != nil || proof != charge.MediaReferenceSnapshot || prompt != strings.TrimSpace(task.Prompt) {
		return ErrGenerationChanged
	}
	return nil
}

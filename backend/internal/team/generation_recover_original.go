package team

import (
	"context"

	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
)

type generationOriginalRecovery interface {
	RecoverTask(context.Context, string, string) (*model.Task, error)
}

// RecoverOriginalMedia lets an authorized member check the existing operation.
// Any managed resubmission remains bound to its original charge and route.
func (g *Generation) RecoverOriginalMedia(ctx context.Context, token, taskID string) (GenerationStatus, error) {
	if g.tasks == nil {
		return GenerationStatus{}, ErrGenerationMode
	}
	member, charge, err := g.authorizedTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if (charge.Kind != "image" && charge.Kind != "video" && !(charge.Kind == "audio" && charge.MediaCharacterProofHash != "")) || (charge.Status != "reserved" && charge.Status != "settled") {
		return GenerationStatus{}, ErrGenerationReview
	}
	status, err := g.StatusByTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if status.Charge.ID != charge.ID || status.Charge.RouteRun != charge.RouteRun ||
		(status.Charge.Status != "reserved" && status.Charge.Status != "settled") ||
		status.Task != model.TaskStatusFailed || status.Outcome == nil ||
		status.Outcome.Phase != "retrievable" ||
		(charge.Kind == "audio" && status.Outcome.Reason != "team_character_audio_recovery_pending") ||
		(charge.Kind != "audio" && status.Outcome.Reason != "provider_result_pending" && (charge.Kind != "image" || status.Outcome.Reason != "image_recovery_pending")) {
		return GenerationStatus{}, ErrGenerationReview
	}
	recoverer, ok := g.tasks.(generationOriginalRecovery)
	if !ok {
		return GenerationStatus{}, ErrGenerationMode
	}
	ctx = localtask.WithTeamManualRecovery(ctx, member.TeamID, taskID, charge.ID, member.ID, secretHash(token), charge.RouteRun)
	if _, err := recoverer.RecoverTask(ctx, member.TeamID, taskID); err != nil {
		return GenerationStatus{}, err
	}
	status, err = g.StatusByTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if status.Charge.ID != charge.ID || status.Charge.RouteRun != charge.RouteRun {
		return GenerationStatus{}, ErrGenerationReview
	}
	return status, nil
}

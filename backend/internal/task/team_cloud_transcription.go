package task

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

const TeamCloudTranscriptionOperation = "team_cloud_transcription"

var ErrTeamCloudTranscriptionFence = errors.New("云端转写的确认信息已变化或结果未确认，未重复发送")

type TeamCloudTranscriptionInput struct {
	TimelineTranscriptionInput
	TeamTranscription TeamTranscriptionScope `json:"teamTranscription"`
	QuoteID           string                 `json:"quoteId"`
	Metadata          map[string]string      `json:"metadata"`
}

func ValidateTeamCloudTranscription(tx *gorm.DB, current *model.Task) (TeamCloudTranscriptionInput, model.TeamTranscriptionQuote, model.TeamGenerationCharge, model.TeamTranscriptionSubmission, error) {
	var input TeamCloudTranscriptionInput
	var quote model.TeamTranscriptionQuote
	var charge model.TeamGenerationCharge
	var submission model.TeamTranscriptionSubmission
	if tx == nil || current == nil || current.Type != model.TaskTypeTimelineTranscription || current.Operation != TeamCloudTranscriptionOperation || current.Provider != "beeftv" || json.Unmarshal([]byte(current.InputJSON), &input) != nil {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	scope := input.TeamTranscription
	if input.QuoteID == "" || input.Model == "" || input.ManagedTokenID == "" || input.ResourceID != scope.ResourceID || current.Model != input.Model || current.UserID != scope.TeamID || current.ProjectID != scope.CanvasID {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND node_id = ? AND resource_id = ? AND operation_id = ?", input.QuoteID, scope.TeamID, scope.MemberID, scope.CanvasID, scope.NodeID, scope.ResourceID, scope.OperationID).First(&quote).Error; err != nil {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	if quote.CanvasRevision != scope.CanvasRevision || quote.ResourceFingerprint != scope.ResourceFingerprint || quote.SourceSHA256 != scope.ContentSHA256 || quote.ConnectionFingerprint != scope.ServiceFingerprint || quote.ModelID != input.Model || quote.Language != input.Language {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	if err := tx.Where("task_id = ? AND team_id = ? AND member_id = ? AND kind = ? AND route_run = ?", current.ID, scope.TeamID, scope.MemberID, "transcription", current.RouteRun).First(&charge).Error; err != nil || charge.CanvasID != scope.CanvasID || charge.NodeID != scope.NodeID || charge.Points != quote.Points || charge.ModelKey != quote.ModelID || charge.RateRevision != quote.RateRevision || charge.ConfigRevision != quote.CatalogRevision || charge.CanvasRevision != quote.CanvasRevision {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	if err := tx.Where("task_id = ? AND team_id = ? AND member_id = ? AND charge_id = ? AND quote_id = ? AND route_run = ?", current.ID, scope.TeamID, scope.MemberID, charge.ID, quote.ID, current.RouteRun).First(&submission).Error; err != nil || submission.OperationID != scope.OperationID || submission.CanvasID != scope.CanvasID || submission.NodeID != scope.NodeID || submission.RequestHash != charge.RequestHash || submission.ChargeFingerprint != model.TeamGenerationChargeFingerprint(charge) || submission.QuoteFingerprint != model.TeamTranscriptionQuoteFingerprint(quote) {
		return input, quote, charge, submission, ErrTeamCloudTranscriptionFence
	}
	var member model.TeamMember
	if err := tx.Where("id = ? AND team_id = ? AND active = ? AND role IN ?", scope.MemberID, scope.TeamID, true, []string{"admin", "editor"}).First(&member).Error; err != nil {
		return input, quote, charge, submission, ErrTeamTranscriptionChanged
	}
	revision, _, fingerprint, err := TeamTranscriptionTarget(tx, scope.TeamID, scope.CanvasID, scope.NodeID, scope.ResourceID)
	if err != nil || revision != scope.CanvasRevision || fingerprint != scope.ResourceFingerprint {
		return input, quote, charge, submission, ErrTeamTranscriptionChanged
	}
	return input, quote, charge, submission, nil
}

func RecoverTeamCloudTranscription(repo *repository.Repository, current *model.Task) (bool, *transcription.Result, error) {
	if current == nil || current.Operation != TeamCloudTranscriptionOperation {
		return false, nil, nil
	}
	if repo == nil || repo.DB() == nil {
		return true, nil, ErrTeamCloudTranscriptionFence
	}
	_, _, charge, submission, err := ValidateTeamCloudTranscription(repo.DB(), current)
	if err != nil || charge.Status != "reserved" {
		return true, nil, ErrTeamCloudTranscriptionFence
	}
	switch submission.State {
	case model.TeamTranscriptionReady:
		return true, nil, nil
	case model.TeamTranscriptionReceived:
		var result transcription.Result
		if json.Unmarshal([]byte(submission.ResultJSON), &result) == nil && len(result.Segments) > 0 {
			return true, &result, nil
		}
	}
	return true, nil, ErrTeamCloudTranscriptionFence
}

func PrepareTeamCloudTranscriptionExecutor(ctx context.Context, repo *repository.Repository, current *model.Task, executor *transcription.Executor, beef *beeftv.Service, credential beeftv.Credential) error {
	if current == nil || current.Operation != TeamCloudTranscriptionOperation {
		return nil
	}
	if repo == nil || repo.DB() == nil || beef == nil || outbound.IsPersonalEgress(ctx) || executor == nil || executor.Media == nil || executor.Client == nil || executor.Client.HTTP == nil || executor.Client.HTTP.Transport == nil {
		return ErrTeamCloudTranscriptionFence
	}
	input, quote, charge, submission, err := ValidateTeamCloudTranscription(repo.DB(), current)
	if err != nil || charge.Status != "reserved" || submission.State != model.TeamTranscriptionReady {
		return ErrTeamCloudTranscriptionFence
	}
	connectionHash, targetHash, err := transcription.TeamCloudConnectionFingerprint(credential)
	if err != nil || credential.TokenID != input.ManagedTokenID || connectionHash != quote.ConnectionFingerprint || targetHash != quote.TargetFingerprint || executor.Client.Model != quote.ModelID || executor.Client.BaseURL != credential.BaseURL || executor.Client.APIKey != credential.APIKey {
		return ErrTeamCloudTranscriptionFence
	}
	media, source, err := executor.Media.Open(ctx, quote.ResourceID)
	if err != nil || source == nil {
		return ErrTeamTranscriptionChanged
	}
	_, resource, _, err := TeamTranscriptionTarget(repo.DB(), quote.TeamID, quote.CanvasID, quote.NodeID, quote.ResourceID)
	if err != nil {
		_ = source.Close()
		return err
	}
	audio, err := transcription.DecodeTeamCloudAudio(ctx, source, media.MimeType, resource.Size)
	_ = source.Close()
	if err != nil || audio.SourceSHA256 != quote.SourceSHA256 || audio.AudioSHA256 != quote.AudioSHA256 || audio.Samples != quote.AudioSamples {
		return ErrTeamTranscriptionChanged
	}
	sourceMedia := executor.Media
	executor.Media = teamCloudMedia{resourceID: quote.ResourceID, wav: audio.WAV}
	executor.PrepareAudio = transcription.PrepareTeamCloudWAV
	client := *executor.Client.HTTP
	client.Transport = &teamCloudTransport{db: repo.DB(), current: *current, beef: beef, credential: credential, media: sourceMedia, next: client.Transport}
	executor.Client.HTTP = &client
	return nil
}

type teamCloudMedia struct {
	resourceID string
	wav        []byte
}

func (m teamCloudMedia) Open(_ context.Context, resourceID string) (transcription.Media, io.ReadCloser, error) {
	if resourceID != m.resourceID {
		return transcription.Media{}, nil, ErrTeamCloudTranscriptionFence
	}
	return transcription.Media{MimeType: "audio/wav"}, io.NopCloser(bytes.NewReader(m.wav)), nil
}

var _ http.RoundTripper = (*teamCloudTransport)(nil)

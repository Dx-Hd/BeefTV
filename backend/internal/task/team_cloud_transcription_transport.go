package task

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"mime"
	"mime/multipart"
	"net/http"
	"strings"
	"time"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/transcription"

	"gorm.io/gorm"
)

type teamCloudTransport struct {
	db         *gorm.DB
	current    model.Task
	beef       *beeftv.Service
	credential beeftv.Credential
	media      transcription.MediaOpener
	next       http.RoundTripper
}

func (t *teamCloudTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	var input TeamCloudTranscriptionInput
	if req == nil || json.Unmarshal([]byte(t.current.InputJSON), &input) != nil {
		return nil, ErrTeamCloudTranscriptionFence
	}
	_, quote, _, _, err := ValidateTeamCloudTranscription(t.db, &t.current)
	if err != nil || validateTeamCloudWire(req, input, quote, t.credential) != nil {
		return nil, ErrTeamCloudTranscriptionFence
	}
	media, source, err := t.media.Open(req.Context(), quote.ResourceID)
	if err != nil || source == nil {
		return nil, ErrTeamTranscriptionChanged
	}
	_, resource, _, targetErr := TeamTranscriptionTarget(t.db, quote.TeamID, quote.CanvasID, quote.NodeID, quote.ResourceID)
	if targetErr != nil {
		_ = source.Close()
		return nil, targetErr
	}
	audio, audioErr := transcription.DecodeTeamCloudAudio(req.Context(), source, media.MimeType, resource.Size)
	_ = source.Close()
	if audioErr != nil || audio.SourceSHA256 != quote.SourceSHA256 || audio.AudioSHA256 != quote.AudioSHA256 || audio.Samples != quote.AudioSamples {
		return nil, ErrTeamTranscriptionChanged
	}
	token := kernel.NewID()
	err = t.db.Transaction(func(tx *gorm.DB) error {
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", quote.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil || locked.RowsAffected != 1 {
			return ErrTeamCloudTranscriptionFence
		}
		var task model.Task
		if err := tx.Where("id = ? AND user_id = ? AND route_run = ? AND status = ? AND lease_owner = ? AND lease_expires_at > ?", t.current.ID, quote.TeamID, t.current.RouteRun, model.TaskStatusRunning, t.current.LeaseOwner, time.Now().UTC()).First(&task).Error; err != nil || task.LeaseOwner == "" || task.InputJSON != t.current.InputJSON {
			return ErrTeamCloudTranscriptionFence
		}
		_, actual, charge, submission, err := ValidateTeamCloudTranscription(tx, &task)
		if err != nil || charge.Status != "reserved" || submission.State != model.TeamTranscriptionReady || model.TeamTranscriptionQuoteFingerprint(actual) != model.TeamTranscriptionQuoteFingerprint(quote) || validateTeamCloudPricing(tx, quote) != nil {
			return ErrTeamCloudTranscriptionFence
		}
		credential, err := t.beef.Resolve()
		connection, target, fingerprintErr := transcription.TeamCloudConnectionFingerprint(credential)
		if err != nil || fingerprintErr != nil || connection != quote.ConnectionFingerprint || target != quote.TargetFingerprint {
			return ErrTeamCloudTranscriptionFence
		}
		updated := tx.Model(&model.TeamTranscriptionSubmission{}).Where("task_id = ? AND state = ? AND charge_fingerprint = ? AND quote_fingerprint = ?", task.ID, model.TeamTranscriptionReady, model.TeamGenerationChargeFingerprint(charge), model.TeamTranscriptionQuoteFingerprint(quote)).Updates(map[string]any{"state": model.TeamTranscriptionSending, "send_token": token})
		if updated.Error != nil || updated.RowsAffected != 1 {
			return ErrTeamCloudTranscriptionFence
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	response, sendErr := t.next.RoundTrip(req)
	state, result := model.TeamTranscriptionUnknown, ""
	if sendErr == nil && response != nil && response.Body != nil {
		body, readErr := io.ReadAll(io.LimitReader(response.Body, (8<<20)+1))
		_ = response.Body.Close()
		response.Body = io.NopCloser(bytes.NewReader(body))
		if readErr == nil && len(body) <= 8<<20 && response.StatusCode == http.StatusOK {
			segments, language, parseErr := transcription.DecodeVerboseJSON(body)
			if parseErr == nil && len(segments) > 0 {
				encoded, encodeErr := json.Marshal(transcription.Result{Segments: segments, SRT: transcription.BuildSRT(segments), Language: language})
				if encodeErr == nil {
					state, result = model.TeamTranscriptionReceived, string(encoded)
				}
			}
		}
	}
	updated := t.db.Model(&model.TeamTranscriptionSubmission{}).Where("task_id = ? AND team_id = ? AND state = ? AND send_token = ?", t.current.ID, quote.TeamID, model.TeamTranscriptionSending, token).Updates(map[string]any{"state": state, "result_json": result, "send_token": ""})
	if updated.Error != nil || updated.RowsAffected != 1 {
		if response != nil && response.Body != nil {
			_ = response.Body.Close()
		}
		return nil, ErrTeamCloudTranscriptionFence
	}
	if sendErr != nil {
		return nil, sendErr
	}
	if response == nil || state != model.TeamTranscriptionReceived {
		if response != nil && response.Body != nil {
			_ = response.Body.Close()
		}
		return nil, ErrTeamCloudTranscriptionFence
	}
	return response, nil
}

func validateTeamCloudWire(req *http.Request, input TeamCloudTranscriptionInput, quote model.TeamTranscriptionQuote, credential beeftv.Credential) error {
	if req.Method != http.MethodPost || req.URL == nil || req.Body == nil || len(req.Header) != 2 || req.Header.Get("Authorization") != "Bearer "+credential.APIKey {
		return ErrTeamCloudTranscriptionFence
	}
	target := sha256.Sum256([]byte(req.URL.String()))
	if hex.EncodeToString(target[:]) != quote.TargetFingerprint {
		return ErrTeamCloudTranscriptionFence
	}
	kind, params, err := mime.ParseMediaType(req.Header.Get("Content-Type"))
	if err != nil || kind != "multipart/form-data" || params["boundary"] == "" {
		return ErrTeamCloudTranscriptionFence
	}
	body, err := io.ReadAll(io.LimitReader(req.Body, (25<<20)+4097))
	_ = req.Body.Close()
	if err != nil || len(body) > (25<<20)+4096 {
		return ErrTeamCloudTranscriptionFence
	}
	reader := multipart.NewReader(bytes.NewReader(body), params["boundary"])
	fields := map[string]string{}
	var wav []byte
	for {
		part, nextErr := reader.NextPart()
		if errors.Is(nextErr, io.EOF) {
			break
		}
		if nextErr != nil {
			return ErrTeamCloudTranscriptionFence
		}
		name := part.FormName()
		if name == "file" {
			if wav != nil || part.FileName() == "" {
				return ErrTeamCloudTranscriptionFence
			}
			wav, err = io.ReadAll(io.LimitReader(part, (25<<20)+1))
			if err != nil || len(wav) > 25<<20 {
				return ErrTeamCloudTranscriptionFence
			}
		} else {
			if (name != "model" && name != "language" && name != "response_format") || part.FileName() != "" {
				return ErrTeamCloudTranscriptionFence
			}
			if _, exists := fields[name]; exists {
				return ErrTeamCloudTranscriptionFence
			}
			value, readErr := io.ReadAll(io.LimitReader(part, 1025))
			if readErr != nil || len(value) > 1024 {
				return ErrTeamCloudTranscriptionFence
			}
			fields[name] = string(value)
		}
	}
	if fields["model"] != quote.ModelID || fields["response_format"] != "verbose_json" || fields["language"] != strings.TrimSpace(input.Language) {
		return ErrTeamCloudTranscriptionFence
	}
	digest, samples, err := transcription.TeamCloudWAVFingerprint(wav)
	if err != nil || digest != quote.AudioSHA256 || samples != quote.AudioSamples {
		return ErrTeamCloudTranscriptionFence
	}
	req.Body = io.NopCloser(bytes.NewReader(body))
	req.ContentLength = int64(len(body))
	req.GetBody = nil
	return nil
}

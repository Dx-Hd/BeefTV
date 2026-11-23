package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/png"
	"io"
	"mime"
	"mime/multipart"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/providerpreset"
	"infinite-canvas/backend/internal/repository"
)

func TeamWorkflowResourceFingerprint(resource model.Resource, content [sha256.Size]byte) (string, error) {
	encoded, err := json.Marshal(struct {
		Version, ID, TeamID, Kind, Status, Provider, Endpoint, Bucket, StorageSettingID, ObjectKey, MimeType, ETag string
		Size, Width, Height                                                                                        int64
		UpdatedAt, Content                                                                                         string
	}{"content-v1", resource.ID, resource.UserID, resource.Kind, string(resource.Status), resource.Provider, resource.Endpoint, resource.Bucket, resource.StorageSettingID, resource.ObjectKey, resource.MimeType, resource.ETag, resource.Size, int64(resource.Width), int64(resource.Height), resource.UpdatedAt.UTC().Format("2006-01-02T15:04:05.999999999Z07:00"), hex.EncodeToString(content[:])})
	if err != nil {
		return "", err
	}
	sum := sha256.Sum256(encoded)
	return hex.EncodeToString(sum[:]), nil
}

func (g *TeamPricingGuard) teamWorkflowImageStep(ctx context.Context, charge *model.TeamGenerationCharge) (*model.TeamCanvasWorkflowRunStep, error) {
	if charge == nil || !strings.HasPrefix(charge.OperationID, "team-workflow-chain:") {
		return nil, nil
	}
	db := g.repo.DB().WithContext(ctx)
	if !db.Migrator().HasTable(&model.TeamCanvasWorkflowRunStep{}) || !db.Migrator().HasTable(&model.TeamCanvasWorkflowRun{}) {
		return nil, errTeamPricingMismatch
	}
	var step model.TeamCanvasWorkflowRunStep
	result := db.Where("team_id = ? AND step_operation_id = ?", charge.TeamID, charge.OperationID).Limit(1).Find(&step)
	if result.Error != nil {
		return nil, result.Error
	}
	if result.RowsAffected == 0 {
		var count int64
		if err := db.Model(&model.TeamCanvasWorkflowRun{}).Where("team_id = ? AND step_operation_id = ?", charge.TeamID, charge.OperationID).Count(&count).Error; err != nil || count != 0 {
			return nil, errTeamPricingMismatch
		}
		return nil, nil
	}
	var run model.TeamCanvasWorkflowRun
	if err := db.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ?", step.RunID, charge.TeamID, charge.MemberID, charge.CanvasID).First(&run).Error; err != nil || step.CanvasNodeID != charge.NodeID || (step.TaskID != "" && step.TaskID != charge.TaskID) || (step.ChargeID != "" && step.ChargeID != charge.ID) {
		return nil, errTeamPricingMismatch
	}
	return &step, nil
}

func (g *TeamPricingGuard) TeamWorkflowImageStep(ctx context.Context, charge *model.TeamGenerationCharge) (bool, error) {
	step, err := g.teamWorkflowImageStep(ctx, charge)
	return step != nil, err
}

func (g *TeamPricingGuard) CheckTeamWorkflowUnsent(ctx context.Context, charge *model.TeamGenerationCharge) error {
	step, err := g.teamWorkflowImageStep(ctx, charge)
	if err != nil || step == nil {
		return err
	}
	db := g.repo.DB().WithContext(ctx)
	var task model.Task
	if err := db.Select("provider_request_id", "image_job_id").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	if task.ProviderRequestID != "" || task.ImageJobID != "" {
		return SubmissionUnknownError{Cause: errTeamPricingMismatch}
	}
	var sent int64
	if err := db.Table("image_submissions AS s").Joins("JOIN route_attempts AS a ON a.id = s.attempt_id").Where("s.task_id = ? AND s.user_id = ? AND a.route_run = ? AND (s.send_count > 0 OR s.response_accepted = ? OR s.team_send_state = ?)", charge.TaskID, charge.TeamID, charge.RouteRun, true, model.TeamSendUncertain).Count(&sent).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	if sent != 0 {
		return SubmissionUnknownError{Cause: errTeamPricingMismatch}
	}
	var attempts int64
	if err := db.Model(&model.RouteAttempt{}).Where("task_id = ? AND route_run = ?", charge.TaskID, charge.RouteRun).Count(&attempts).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	if attempts > 1 {
		return SubmissionUnknownError{Cause: errTeamPricingMismatch}
	}
	var receipts int64
	if err := repository.TeamMediaCreateReceipts(db, charge.TaskID, charge.TeamID).Count(&receipts).Error; err != nil {
		return SubmissionUnknownError{Cause: err}
	}
	if receipts != 0 {
		return SubmissionUnknownError{Cause: errTeamPricingMismatch}
	}
	return nil
}

func (g *TeamPricingGuard) checkWorkflowImageReference(ctx context.Context, charge *model.TeamGenerationCharge, key string, content [sha256.Size]byte) error {
	step, err := g.teamWorkflowImageStep(ctx, charge)
	if err != nil || step == nil {
		return err
	}
	if err := g.CheckTeamWorkflowUnsent(ctx, charge); err != nil {
		return err
	}
	db := g.repo.DB().WithContext(ctx)
	references, version, err := workflowImageReferences(step)
	if err != nil || step.Sequence < 1 || len(references) == 0 || charge.HasMask {
		return errTeamPricingMismatch
	}
	matched := false
	for _, reference := range references {
		if key != "resource:"+reference.ResourceID {
			continue
		}
		matched = true
		var parents []model.TeamCanvasWorkflowRunStep
		if err := db.Where("team_id = ? AND run_id = ? AND canvas_node_id = ? AND sequence < ? AND status = ?", charge.TeamID, step.RunID, reference.CanvasID, step.Sequence, "succeeded").Limit(2).Find(&parents).Error; err != nil || len(parents) != 1 {
			return errTeamPricingMismatch
		}
		previous := parents[0]
		if (version == 0 && previous.Sequence != step.Sequence-1) || (version > 0 && reference.NodeID != previous.NodeID) || previous.ResourceID != reference.ResourceID || previous.ResourceFingerprint != reference.Fingerprint {
			return errTeamPricingMismatch
		}
		var resource model.Resource
		if err := db.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", reference.ResourceID, charge.TeamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil {
			return errTeamPricingMismatch
		}
		fingerprint, err := TeamWorkflowResourceFingerprint(resource, content)
		if err != nil || fingerprint != reference.Fingerprint {
			return errTeamPricingMismatch
		}
	}
	if !matched {
		return errTeamPricingMismatch
	}
	return nil
}

func (g *TeamPricingGuard) CheckImageEdit(ctx context.Context, config Config, contentType string, body []byte) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	_, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || charge.Kind != "image" || charge.ImageReferenceSnapshot == "" || config.CredentialRef != "" || providerpreset.IsBeefTVEndpoint(config.BaseURL) || config.Model != modelID || config.InterfaceType != string(model.ChannelInterfaceOpenAIImage) || (config.TransparentBackground == "true") != charge.TransparentBackground {
		return errTeamPricingMismatch
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var admitted struct {
		model.TeamMediaReferences
		Prompt               string                           `json:"prompt"`
		TeamCharacterContext *model.TeamMediaCharacterContext `json:"teamCharacterContext"`
		Config               struct {
			SystemPrompt string `json:"systemPrompt"`
		} `json:"config"`
	}
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || config.SystemPrompt != admitted.Config.SystemPrompt || len(admitted.Images) == 0 || len(admitted.Images) > 16 || len(admitted.Videos) != 0 || len(admitted.Audios) != 0 || (admitted.Mask != nil) != charge.HasMask {
		return errTeamPricingMismatch
	}
	character := admitted.TeamCharacterContext
	if charge.MediaCharacterProofHash != "" || character != nil {
		if character == nil || charge.MediaCharacterProofHash == "" || character.ProofHash != charge.MediaCharacterProofHash || len(character.References) != len(admitted.Images) || admitted.Mask != nil {
			return errTeamPricingMismatch
		}
	}
	if (charge.MediaReferenceSnapshot != "" && charge.MediaReferenceSnapshot != admitted.TeamMediaReferences.Snapshot()) || (charge.HasMask && charge.MediaReferenceSnapshot == "") {
		return errTeamPricingMismatch
	}
	keys := make([]string, 0, len(admitted.Images))
	for _, reference := range admitted.Images {
		keys = append(keys, reference.StorageKey)
	}
	if model.TeamImageReferenceSnapshot(keys) != charge.ImageReferenceSnapshot {
		return errTeamPricingMismatch
	}
	workflowStep, err := g.teamWorkflowImageStep(ctx, charge)
	if err != nil {
		return err
	}
	workflow := workflowStep != nil
	if workflow && (charge.HasMask || matchWorkflowImageReferences(workflowStep, keys) != nil) {
		return errTeamPricingMismatch
	}
	mediaType, params, err := mime.ParseMediaType(contentType)
	if err != nil || mediaType != "multipart/form-data" || params["boundary"] == "" {
		return errTeamPricingMismatch
	}
	reader := multipart.NewReader(bytes.NewReader(body), params["boundary"])
	fields := map[string]string{}
	images, masks := 0, 0
	var sourceSize, maskSize image.Config
	for {
		part, err := reader.NextRawPart()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return errTeamPricingMismatch
		}
		name := part.FormName()
		if (name == "image" || name == "mask") && part.FileName() != "" {
			key := ""
			if name == "image" {
				if images >= len(keys) {
					return errTeamPricingMismatch
				}
				key = keys[images]
			} else {
				if admitted.Mask == nil || masks != 0 {
					return errTeamPricingMismatch
				}
				key = admitted.Mask.StorageKey
			}
			data, err := io.ReadAll(part)
			if err != nil {
				return errTeamPricingMismatch
			}
			if name == "image" && character != nil {
				expected := character.References[images]
				if expected.Kind != "image" || expected.StorageKey != key || !characterReferenceMatches(expected, bytes.NewReader(data), int64(len(data)), part.Header.Get("Content-Type")) {
					return errTeamPricingMismatch
				}
			}
			size, err := g.checkOwnedTeamImage(ctx, charge.TeamID, key, data, part.Header.Get("Content-Type"))
			if err != nil {
				return err
			}
			if name == "image" {
				if workflow {
					if err := g.checkWorkflowImageReference(ctx, charge, key, sha256.Sum256(data)); err != nil {
						return err
					}
				}
				if images == 0 {
					sourceSize = size
				}
				images++
			} else {
				partType, _, parseErr := mime.ParseMediaType(part.Header.Get("Content-Type"))
				if parseErr != nil || partType != "image/png" {
					return errTeamPricingMismatch
				}
				decoded, err := png.Decode(bytes.NewReader(data))
				if err != nil {
					return errTeamPricingMismatch
				}
				maskSize = image.Config{Width: decoded.Bounds().Dx(), Height: decoded.Bounds().Dy()}
				masks++
			}
			continue
		}
		if part.FileName() != "" {
			return errTeamPricingMismatch
		}
		switch name {
		case "model", "prompt", "n", "size", "quality", "response_format", "output_format", "background":
		default:
			return errTeamPricingMismatch
		}
		if _, exists := fields[name]; exists {
			return errTeamPricingMismatch
		}
		value, err := io.ReadAll(io.LimitReader(part, 4<<20+1))
		if err != nil || len(value) > 4<<20 {
			return errTeamPricingMismatch
		}
		fields[name] = string(value)
	}
	if images != len(keys) || (masks == 1) != charge.HasMask || (charge.HasMask && (sourceSize.Width != maskSize.Width || sourceSize.Height != maskSize.Height)) || fields["model"] != modelID || fields["prompt"] != WithSystemPrompt(config, admitted.Prompt) || fields["n"] != "1" || fields["size"] != charge.Resolution || fields["quality"] != charge.Quality || (fields["response_format"] != "" && fields["response_format"] != "b64_json" && fields["response_format"] != "url") || (fields["output_format"] != "" && fields["output_format"] != "png") {
		return errTeamPricingMismatch
	}
	if charge.TransparentBackground {
		if fields["background"] != "transparent" {
			return errTeamPricingMismatch
		}
	} else if _, present := fields["background"]; present {
		return errTeamPricingMismatch
	}
	return nil
}

func (g *TeamPricingGuard) checkOwnedTeamImage(ctx context.Context, teamID, key string, data []byte, mimeType string) (image.Config, error) {
	var empty image.Config
	if ValidateImageArtifact(data, mimeType) != nil {
		return empty, errTeamPricingMismatch
	}
	size, _, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil {
		return empty, errTeamPricingMismatch
	}
	runtime, ok := RuntimeFromContext(ctx)
	if !ok || runtime.Resources == nil || len(key) <= len("resource:") || key[:len("resource:")] != "resource:" {
		return empty, errTeamPricingMismatch
	}
	resourceID := key[len("resource:"):]
	resource, source, err := runtime.Resources.Open(teamID, resourceID)
	if err != nil {
		return empty, errTeamPricingMismatch
	}
	defer source.Close()
	if resource.ID != resourceID || resource.UserID != teamID || resource.Kind != "image" || resource.Status != "ready" {
		return empty, errTeamPricingMismatch
	}
	hash := sha256.New()
	length, err := io.Copy(hash, io.LimitReader(source, int64(len(data))+1))
	actualHash := sha256.Sum256(data)
	if err != nil || length != int64(len(data)) || !bytes.Equal(hash.Sum(nil), actualHash[:]) {
		return empty, errTeamPricingMismatch
	}
	return size, nil
}

package generation

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/topaz"
)

func (g *TeamPricingGuard) teamUpscaleBinding(ctx context.Context, input Input, charge *model.TeamGenerationCharge) (*model.TeamUpscaleSubmission, error) {
	if charge == nil || charge.Kind != "upscale" || input.Upscale == nil || charge.TaskID != TaskExecutionID(ctx) || charge.TeamID != CanonicalCallMeta(ctx).UserID || (charge.Status != "reserved" && charge.Status != "settled") {
		return nil, errTeamPricingMismatch
	}
	var binding model.TeamUpscaleSubmission
	if err := g.repo.DB().WithContext(ctx).Where("task_id = ? AND team_id = ? AND charge_id = ?", charge.TaskID, charge.TeamID, charge.ID).First(&binding).Error; err != nil {
		return nil, errTeamPricingMismatch
	}
	if binding.MemberID != charge.MemberID || binding.CanvasID != charge.CanvasID || binding.OutputNodeID != charge.NodeID || binding.Points != charge.Points || binding.RateRevision != charge.RateRevision || binding.CanvasRevision != charge.CanvasRevision || binding.RequestHash != charge.RequestHash || binding.RouteRun != charge.RouteRun || binding.ChargeFingerprint != model.TeamGenerationChargeFingerprint(*charge) || (binding.MediaType != "image" && binding.MediaType != "video") || binding.ModelID != topaz.ModelID(binding.Model) || binding.ModelID == "" || charge.ModelKey != beeftv.ChannelID+"::"+binding.ModelID || input.Mode != binding.MediaType || input.Config.Model != binding.ModelID || !managedConnection(input.Config) || input.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || input.Upscale.Factor != binding.Scale || input.Metadata["nodeId"] != binding.OutputNodeID || input.Metadata["operation"] != "media.upscale.topaz" {
		return nil, errTeamPricingMismatch
	}
	request := topaz.Request{ResourceID: binding.ResourceID, ChannelID: "beeftv", Mode: binding.Mode, Model: binding.Model, Scale: float64(binding.Scale), OutputFormat: binding.OutputFormat}
	if topaz.Validate(request, binding.MediaType) != nil || ValidateUpscaleInput(input) != nil {
		return nil, errTeamPricingMismatch
	}
	refs, inputFormat := input.ReferenceImages, binding.OutputFormat
	if binding.MediaType == "video" {
		refs, inputFormat = input.ReferenceVideos, ""
		if binding.SourceDurationMs <= 0 || binding.SourceDurationMs > 300000 || !teamUpscaleVideoMIME(binding.SourceMIME) {
			return nil, errTeamPricingMismatch
		}
	} else if binding.SourceDurationMs != 0 || !teamUpscaleSourceMIME(binding.SourceMIME) {
		return nil, errTeamPricingMismatch
	}
	if input.Upscale.OutputFormat != inputFormat || len(refs) != 1 || refs[0].StorageKey != "resource:"+binding.ResourceID || !strings.EqualFold(refs[0].MimeType, binding.SourceMIME) || refs[0].Width != int(binding.SourceWidth) || refs[0].Height != int(binding.SourceHeight) || refs[0].DurationMs != binding.SourceDurationMs {
		return nil, errTeamPricingMismatch
	}
	if len(binding.SourceSHA256) != sha256.Size*2 || binding.SourceSize <= 0 || binding.SourceWidth <= 0 || binding.SourceHeight <= 0 || binding.CanvasRevision <= 0 || binding.RateRevision <= 0 || binding.ProcessorNodeID == "" || binding.SourceNodeID == "" || binding.ResourceID == "" {
		return nil, errTeamPricingMismatch
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("id", "user_id", "project_id", "type", "operation", "route_run", "input_json").Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return nil, errTeamPricingMismatch
	}
	var admitted Input
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || task.ProjectID != binding.CanvasID || task.Type != "canvas_"+binding.MediaType || task.Operation != "media.upscale.topaz" || task.RouteRun != binding.RouteRun || admitted.Upscale == nil || admitted.Mode != input.Mode || admitted.Config.Model != input.Config.Model || admitted.Config.CredentialRef != beeftv.CredentialRef || admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion || *admitted.Upscale != *input.Upscale || ValidateUpscaleInput(admitted) != nil || admitted.Metadata["nodeId"] != binding.OutputNodeID || admitted.Metadata["operation"] != "media.upscale.topaz" {
		return nil, errTeamPricingMismatch
	}
	admittedRefs := admitted.ReferenceImages
	if binding.MediaType == "video" {
		admittedRefs = admitted.ReferenceVideos
	}
	if len(admittedRefs) != 1 || admittedRefs[0] != refs[0] {
		return nil, errTeamPricingMismatch
	}
	return &binding, nil
}

func (g *TeamPricingGuard) checkTeamUpscalePrice(ctx context.Context, binding *model.TeamUpscaleSubmission, charge *model.TeamGenerationCharge) error {
	quote, err := points.New(g.repo.DB().WithContext(ctx)).QuoteUpscale(points.UpscaleTarget{MediaType: binding.MediaType, Mode: binding.Mode, Model: binding.Model, Scale: binding.Scale, OutputFormat: binding.OutputFormat, SourceWidth: binding.SourceWidth, SourceHeight: binding.SourceHeight, DurationMs: binding.SourceDurationMs})
	if err != nil || quote.RateRevision != binding.RateRevision || quote.Points != binding.Points || quote.Points != charge.Points || quote.APICostMicros != charge.APICostMicros {
		return errTeamPricingMismatch
	}
	return nil
}

func (g *TeamPricingGuard) checkManagedUpscale(ctx context.Context, input Input, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference, client *beeftv.MediaClient) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	binding, err := g.teamUpscaleBinding(ctx, input, charge)
	if err != nil || charge.Status != "reserved" {
		return errTeamPricingMismatch
	}
	if err := g.checkTeamUpscalePrice(ctx, binding, charge); err != nil {
		return err
	}
	if err := g.checkManagedFrozenRequest(ctx, charge); err != nil {
		return err
	}
	if client == nil || request.TaskRef == "" || request.TaskRef != SubmissionKeyFromContext(ctx) || request.MediaType != "upscale" || request.Model != binding.ModelID || request.Operation != "upscale" || request.Input.Prompt != "" || len(request.Input.References) != 0 || request.Options["upscale_factor"] != binding.Scale || len(refs) != 1 || refs[0].StorageKey != "resource:"+binding.ResourceID || refs[0].Kind != binding.MediaType || refs[0].Role != "source" || refs[0].URL != "" || refs[0].DataURL != "" || !strings.EqualFold(refs[0].MIME, binding.SourceMIME) {
		return errTeamPricingMismatch
	}
	if binding.MediaType == "image" {
		if len(request.Options) != 3 || request.Options["output_format"] != binding.OutputFormat || request.Options["face_enhancement"] != false {
			return errTeamPricingMismatch
		}
	} else if len(request.Options) != 2 || request.Options["H264_output"] != true || binding.OutputFormat != "mp4" {
		return errTeamPricingMismatch
	}
	runtime, ok := RuntimeFromContext(ctx)
	if !ok || runtime.Resources == nil || runtime.ManagedMedia == nil {
		return errTeamPricingMismatch
	}
	var resource model.Resource
	if err := g.repo.DB().WithContext(ctx).Where("id = ? AND user_id = ? AND kind = ? AND status = ?", binding.ResourceID, binding.TeamID, binding.MediaType, model.ResourceStatusReady).First(&resource).Error; err != nil || !strings.EqualFold(resource.MimeType, binding.SourceMIME) {
		return errTeamPricingMismatch
	}
	info, body, err := runtime.Resources.Open(binding.TeamID, binding.ResourceID)
	if err != nil || body == nil {
		return errTeamPricingMismatch
	}
	if info.ID != binding.ResourceID || info.UserID != binding.TeamID || info.Kind != binding.MediaType || info.Status != string(model.ResourceStatusReady) || !strings.EqualFold(info.MimeType, binding.SourceMIME) {
		body.Close()
		return errTeamPricingMismatch
	}
	facts, err := InspectTeamUpscaleSource(ctx, binding.MediaType, info.MimeType, body)
	body.Close()
	if err != nil || facts.SHA256 != binding.SourceSHA256 || facts.Width != binding.SourceWidth || facts.Height != binding.SourceHeight || facts.DurationMs != binding.SourceDurationMs || facts.Size != binding.SourceSize {
		return errTeamPricingMismatch
	}
	decoded, err := hex.DecodeString(binding.SourceSHA256)
	if err != nil || len(decoded) != sha256.Size {
		return errTeamPricingMismatch
	}
	var digest [sha256.Size]byte
	copy(digest[:], decoded)
	client.Open = func(_ context.Context, key string) (io.ReadCloser, string, int64, error) {
		if key != "resource:"+binding.ResourceID {
			return nil, "", 0, errTeamPricingMismatch
		}
		current, stream, openErr := runtime.Resources.Open(binding.TeamID, binding.ResourceID)
		if openErr != nil || stream == nil {
			return nil, "", 0, errTeamPricingMismatch
		}
		if current.ID != binding.ResourceID || current.UserID != binding.TeamID || current.Kind != binding.MediaType || current.Status != string(model.ResourceStatusReady) || !strings.EqualFold(current.MimeType, binding.SourceMIME) {
			stream.Close()
			return nil, "", 0, errTeamPricingMismatch
		}
		return &verifiedTeamImageReader{ReadCloser: stream, hash: sha256.New(), expected: digest}, current.MimeType, binding.SourceSize, nil
	}
	client.State = teamManagedMediaState{state: runtime.ManagedMedia, validate: func(checkCtx context.Context) error {
		latest, checkErr := g.charge(checkCtx)
		if checkErr != nil || latest == nil || latest.Status != "reserved" || model.TeamGenerationChargeFingerprint(*latest) != binding.ChargeFingerprint {
			return errTeamPricingMismatch
		}
		currentBinding, checkErr := g.teamUpscaleBinding(checkCtx, input, latest)
		if checkErr != nil && !errors.Is(checkErr, context.Canceled) {
			return errTeamPricingMismatch
		}
		if checkErr != nil {
			return checkErr
		}
		return g.checkTeamUpscalePrice(checkCtx, currentBinding, latest)
	}}
	return nil
}

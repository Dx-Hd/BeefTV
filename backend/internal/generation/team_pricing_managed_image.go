package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"hash"
	"image"
	"image/png"
	"io"
	"strings"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
)

type teamManagedImageReferencesKey struct{}

type teamManagedImageReference struct {
	digest [sha256.Size]byte
	mime   string
}

type teamManagedImageReferences struct {
	teamID     string
	digests    map[string]teamManagedImageReference
	revalidate func(context.Context) error
}

func (g *TeamPricingGuard) checkManagedImage(ctx context.Context, config Config, request beeftv.MediaRequest, refs []beeftv.LocalMediaReference) error {
	charge, err := g.charge(ctx)
	if err != nil || charge == nil {
		return err
	}
	validated, _ := ctx.Value(teamManagedImageReferencesKey{}).(*teamManagedImageReferences)
	if validated != nil {
		validated.teamID = charge.TeamID
	}
	if err := g.checkManagedFrozenRequest(ctx, charge); err != nil {
		return err
	}
	channelID, modelID := modelcatalog.SplitModelKey(charge.ModelKey)
	if charge.Status != "reserved" || charge.Kind != "image" || channelID != beeftv.ChannelID ||
		charge.CanvasID == "" || charge.NodeID == "" || charge.Points < 0 || charge.APICostMicros < 0 ||
		!managedConnection(config) || config.MediaProtocolVersion != beeftv.MediaProtocolVersion ||
		config.Model != modelID || request.Model != modelID || request.MediaType != "image" ||
		request.TaskRef == "" || request.TaskRef != SubmissionKeyFromContext(ctx) || len(request.Input.References) != 0 {
		return errTeamPricingMismatch
	}
	var task model.Task
	if err := g.repo.DB().WithContext(ctx).Select("type", "status", "project_id", "prompt", "input_json").
		Where("id = ? AND user_id = ?", charge.TaskID, charge.TeamID).First(&task).Error; err != nil {
		return err
	}
	var admitted Input
	if json.Unmarshal([]byte(task.InputJSON), &admitted) != nil || task.Type != "canvas_image" ||
		(task.Status != model.TaskStatusQueued && task.Status != model.TaskStatusRunning) ||
		task.ProjectID != charge.CanvasID || admitted.Mode != "image" || admitted.Upscale != nil ||
		admitted.Metadata["nodeId"] != charge.NodeID || strings.TrimSpace(admitted.Prompt) == "" || task.Prompt != strings.TrimSpace(admitted.Prompt) ||
		admitted.Config.Model != modelID || admitted.Config.CredentialRef != beeftv.CredentialRef ||
		admitted.Config.MediaProtocolVersion != beeftv.MediaProtocolVersion ||
		admitted.Config.SystemPrompt != config.SystemPrompt || request.Input.Prompt != WithSystemPrompt(config, admitted.Prompt) {
		return errTeamPricingMismatch
	}
	if !sameManagedImagePrice(config.Size, charge.Resolution) || !sameManagedImagePrice(admitted.Config.Size, charge.Resolution) ||
		!sameManagedImagePrice(config.Quality, charge.Quality) || !sameManagedImagePrice(admitted.Config.Quality, charge.Quality) ||
		config.Count != "1" || admitted.Config.Count != "1" ||
		unpricedManagedImageConfig(config) || unpricedManagedImageConfig(admitted.Config) {
		return errTeamPricingMismatch
	}
	actualTransparent, valid := managedImageTransparent(config.TransparentBackground)
	admittedTransparent, admittedValid := managedImageTransparent(admitted.Config.TransparentBackground)
	if !valid || !admittedValid || actualTransparent != charge.TransparentBackground || admittedTransparent != charge.TransparentBackground {
		return errTeamPricingMismatch
	}
	for key := range request.Options {
		switch key {
		case "size", "quality", "n", "background", "output_format":
		default:
			return errTeamPricingMismatch
		}
	}
	size, sizeOK := request.Options["size"].(string)
	quality, qualityOK := request.Options["quality"].(string)
	if !sizeOK || !qualityOK || !sameManagedImagePrice(size, charge.Resolution) || !sameManagedImagePrice(quality, charge.Quality) ||
		!managedImageSingleOutput(request.Options["n"]) {
		return errTeamPricingMismatch
	}
	if value, present := request.Options["background"]; charge.TransparentBackground {
		if !present || value != "transparent" {
			return errTeamPricingMismatch
		}
	} else if present {
		return errTeamPricingMismatch
	}
	output, outputPresent := request.Options["output_format"]
	if charge.TransparentBackground {
		if !outputPresent || output != "png" {
			return errTeamPricingMismatch
		}
	} else if outputPresent {
		return errTeamPricingMismatch
	}
	if len(admitted.ReferenceImages) > 16 || len(admitted.ReferenceVideos) != 0 || len(admitted.ReferenceAudios) != 0 ||
		(admitted.Mask != nil) != charge.HasMask || (charge.HasMask && len(admitted.ReferenceImages) == 0) ||
		len(refs) != len(admitted.ReferenceImages)+boolCount(charge.HasMask) {
		return errTeamPricingMismatch
	}
	operation := "generate"
	if len(refs) != 0 {
		operation = "edit"
	}
	if request.Operation != operation {
		return errTeamPricingMismatch
	}
	keys := make([]string, 0, len(admitted.ReferenceImages))
	var snapshot model.TeamMediaReferences
	for _, item := range admitted.ReferenceImages {
		keys = append(keys, item.StorageKey)
		snapshot.Images = append(snapshot.Images, model.TeamMediaReference{StorageKey: item.StorageKey})
	}
	if admitted.Mask != nil {
		snapshot.Mask = &model.TeamMediaReference{StorageKey: admitted.Mask.StorageKey}
	}
	if model.TeamImageReferenceSnapshot(keys) != charge.ImageReferenceSnapshot || snapshot.Snapshot() != charge.MediaReferenceSnapshot {
		return errTeamPricingMismatch
	}
	workflowStep, err := g.teamWorkflowImageStep(ctx, charge)
	if err != nil {
		return err
	}
	workflow := workflowStep != nil
	if workflow {
		if charge.HasMask || matchWorkflowImageReferences(workflowStep, keys) != nil {
			return errTeamPricingMismatch
		}
		if err := g.CheckTeamWorkflowUnsent(ctx, charge); err != nil {
			return err
		}
		if validated != nil {
			validated.revalidate = func(ctx context.Context) error { return g.CheckTeamWorkflowUnsent(ctx, charge) }
		}
	}
	if len(refs) == 0 {
		return nil
	}
	runtime, ok := RuntimeFromContext(ctx)
	if !ok || runtime.Resources == nil || runtime.Call.UserID != charge.TeamID {
		return errTeamPricingMismatch
	}
	if validated != nil {
		validated.digests = make(map[string]teamManagedImageReference, len(refs))
	}
	var sourceSize image.Config
	for index, ref := range refs {
		var item Media
		role := "reference"
		if index < len(admitted.ReferenceImages) {
			item = admitted.ReferenceImages[index]
		} else {
			item, role = *admitted.Mask, "mask"
		}
		if !strings.HasPrefix(item.StorageKey, "resource:") || strings.TrimPrefix(item.StorageKey, "resource:") == "" ||
			ref.Kind != "image" || ref.Role != role || ref.StorageKey != item.StorageKey ||
			item.URL != "" || item.DataURL != "" || ref.URL != "" || ref.DataURL != "" || ref.MIME != item.MimeType {
			return errTeamPricingMismatch
		}
		resourceID := strings.TrimPrefix(item.StorageKey, "resource:")
		var resource model.Resource
		if err := g.repo.DB().WithContext(ctx).Select("id", "user_id", "kind", "status", "mime_type").
			Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, charge.TeamID, "image", model.ResourceStatusReady).
			First(&resource).Error; err != nil || (ref.MIME != "" && !strings.EqualFold(ref.MIME, resource.MimeType)) ||
			(role == "mask" && !strings.EqualFold(resource.MimeType, "image/png")) {
			return errTeamPricingMismatch
		}
		digest, dimensions, err := inspectTeamManagedImage(ctx, runtime.Resources, charge.TeamID, resource, role == "mask", index == 0 && charge.HasMask)
		if err != nil {
			return err
		}
		if workflow {
			if err := g.checkWorkflowImageReference(ctx, charge, item.StorageKey, digest); err != nil {
				return err
			}
			if validated != nil {
				key := item.StorageKey
				previous := validated.revalidate
				validated.revalidate = func(ctx context.Context) error {
					if previous != nil {
						if err := previous(ctx); err != nil {
							return err
						}
					}
					return g.recheckWorkflowManagedImage(ctx, charge, key, runtime.Resources)
				}
			}
		}
		if index == 0 && charge.HasMask {
			sourceSize = dimensions
		}
		if role == "mask" && (dimensions.Width != sourceSize.Width || dimensions.Height != sourceSize.Height) {
			return errTeamPricingMismatch
		}
		if validated != nil {
			if previous, exists := validated.digests[item.StorageKey]; exists && previous.digest != digest {
				return errTeamPricingMismatch
			}
			validated.digests[item.StorageKey] = teamManagedImageReference{digest: digest, mime: resource.MimeType}
		}
	}
	if _, exists := admitted.Metadata["emotionComposite"]; exists {
		if err := g.checkEmotionSource(ctx, charge); err != nil {
			return err
		}
		if validated != nil {
			previous := validated.revalidate
			validated.revalidate = func(ctx context.Context) error {
				if previous != nil {
					if err := previous(ctx); err != nil {
						return err
					}
				}
				return g.checkEmotionSource(ctx, charge)
			}
		}
	}
	return nil
}

func (g *TeamPricingGuard) recheckWorkflowManagedImage(ctx context.Context, charge *model.TeamGenerationCharge, key string, resources ResourcePort) error {
	if !strings.HasPrefix(key, "resource:") || resources == nil {
		return errTeamPricingMismatch
	}
	var resource model.Resource
	if err := g.repo.DB().WithContext(ctx).Where("id = ? AND user_id = ? AND kind = ? AND status = ?", strings.TrimPrefix(key, "resource:"), charge.TeamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil {
		return errTeamPricingMismatch
	}
	digest, _, err := inspectTeamManagedImage(ctx, resources, charge.TeamID, resource, false, false)
	if err != nil {
		return err
	}
	return g.checkWorkflowImageReference(ctx, charge, key, digest)
}

func sameManagedImagePrice(value, priced string) bool {
	return strings.TrimSpace(value) != "" && strings.TrimSpace(priced) != "" && strings.EqualFold(strings.TrimSpace(value), strings.TrimSpace(priced))
}

func managedImageTransparent(value string) (bool, bool) {
	switch value {
	case "", "false":
		return false, true
	case "true":
		return true, true
	default:
		return false, false
	}
}

func unpricedManagedImageConfig(config Config) bool {
	return config.SeedreamMode != "" || config.SeedreamMaxImages != "" || config.SeedreamOptimize != "" ||
		config.SeedreamWatermark != "" || config.SeedreamOutputFormat != ""
}

func managedImageSingleOutput(value any) bool {
	switch n := value.(type) {
	case int:
		return n == 1
	case float64:
		return n == 1
	default:
		return false
	}
}

func boolCount(value bool) int {
	if value {
		return 1
	}
	return 0
}

type teamImageHash struct {
	hash.Hash
	size int64
}

func (h *teamImageHash) Write(p []byte) (int, error) {
	n, err := h.Hash.Write(p)
	h.size += int64(n)
	return n, err
}

type teamImageContextReader struct {
	ctx context.Context
	r   io.Reader
}

func (r teamImageContextReader) Read(p []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.r.Read(p)
}

func inspectTeamManagedImage(ctx context.Context, resources ResourcePort, teamID string, resource model.Resource, mask, source bool) ([sha256.Size]byte, image.Config, error) {
	var digest [sha256.Size]byte
	var dimensions image.Config
	info, body, err := resources.Open(teamID, resource.ID)
	if err != nil || body == nil {
		return digest, dimensions, errTeamPricingMismatch
	}
	defer body.Close()
	if info.ID != resource.ID || info.UserID != teamID || info.Kind != "image" || info.Status != string(model.ResourceStatusReady) ||
		!strings.EqualFold(info.MimeType, resource.MimeType) {
		return digest, dimensions, errTeamPricingMismatch
	}
	h := &teamImageHash{Hash: sha256.New()}
	reader := teamImageContextReader{ctx: ctx, r: body}
	stream := io.TeeReader(reader, h)
	if mask {
		var decoded image.Image
		decoded, err = png.Decode(stream)
		if err == nil {
			dimensions.Width, dimensions.Height = decoded.Bounds().Dx(), decoded.Bounds().Dy()
		}
	} else if source {
		dimensions, _, err = image.DecodeConfig(stream)
	}
	if err != nil || (mask || source) && (dimensions.Width <= 0 || dimensions.Height <= 0) {
		return digest, dimensions, errTeamPricingMismatch
	}
	if _, err = io.Copy(h, reader); err != nil || h.size == 0 {
		return digest, dimensions, errTeamPricingMismatch
	}
	copy(digest[:], h.Sum(nil))
	return digest, dimensions, nil
}

// Force the uploader to use a private spool and verify its bytes before requesting an upload ticket.
func (v *teamManagedImageReferences) open(resources ResourcePort) func(context.Context, string) (io.ReadCloser, string, int64, error) {
	return func(_ context.Context, key string) (io.ReadCloser, string, int64, error) {
		verified, ok := v.digests[key]
		if !ok || resources == nil {
			return nil, "", 0, errTeamPricingMismatch
		}
		id := strings.TrimPrefix(key, "resource:")
		info, body, err := resources.Open(v.teamID, id)
		if err != nil || body == nil {
			return nil, "", 0, errTeamPricingMismatch
		}
		if info.ID != id || info.UserID != v.teamID || info.Kind != "image" || info.Status != string(model.ResourceStatusReady) || !strings.EqualFold(info.MimeType, verified.mime) {
			body.Close()
			return nil, "", 0, errTeamPricingMismatch
		}
		return &verifiedTeamImageReader{ReadCloser: body, hash: sha256.New(), expected: verified.digest}, info.MimeType, info.Size, nil
	}
}

type verifiedTeamImageReader struct {
	io.ReadCloser
	hash     hash.Hash
	expected [sha256.Size]byte
}

func (r *verifiedTeamImageReader) Read(p []byte) (int, error) {
	n, err := r.ReadCloser.Read(p)
	if n > 0 {
		_, _ = r.hash.Write(p[:n])
	}
	if err == io.EOF && !bytes.Equal(r.hash.Sum(nil), r.expected[:]) {
		return n, errTeamPricingMismatch
	}
	return n, err
}

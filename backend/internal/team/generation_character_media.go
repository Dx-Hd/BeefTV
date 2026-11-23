package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

const maxCharacterMediaBytes = 64 << 20

// characterMediaSelection comes from the saved character version, never from
// the display fields cached on a canvas node.
type characterMediaSelection struct {
	NodeID       string
	AssetID      string
	VersionID    string
	Policy       string
	Definition   string
	Prompt       string
	Images       []characterMediaItem
	Voice        *characterMediaItem
	VoiceProfile string
	VoiceBinding string
}

type characterMediaItem struct {
	Role       string
	BindingID  string
	StorageKey string
	Content    characterMediaContent
}

type characterMediaContent struct {
	SHA256   string
	Bytes    int64
	MIME     string
	Duration int64
}

type characterMediaResources struct {
	tx     *gorm.DB
	domain operations.Domain
	teamID string
	bytes  int64
	proofs map[string]characterMediaContent
}

func (r *characterMediaResources) item(id, kind, role, binding string) (characterMediaItem, error) {
	key := kind + ":" + id
	proof, cached := r.proofs[key]
	if !cached {
		reader, ok := r.domain.(interface {
			TeamOwnedMediaDigest(context.Context, string, string, string, int64) (*model.Resource, [sha256.Size]byte, error)
		})
		if !ok || r.tx.Statement == nil {
			return characterMediaItem{}, ErrGenerationMode
		}
		resource, digest, err := reader.TeamOwnedMediaDigest(r.tx.Statement.Context, r.teamID, id, kind, maxCharacterMediaBytes-r.bytes)
		if err != nil {
			return characterMediaItem{}, ErrGenerationMode
		}
		proof = characterMediaContent{SHA256: hex.EncodeToString(digest[:]), Bytes: resource.Size, MIME: resource.MimeType, Duration: resource.DurationMs}
		if r.proofs == nil {
			r.proofs = make(map[string]characterMediaContent)
		}
		r.bytes += resource.Size
		r.proofs[key] = proof
	}
	return characterMediaItem{Role: role, BindingID: binding, StorageKey: "resource:" + id, Content: proof}, nil
}

func resolveCharacterMedia(resources *characterMediaResources, canvasID, nodeID string, metadata map[string]any, imageLimit int, includeVoice bool) (characterMediaSelection, error) {
	if imageLimit < 1 || imageLimit > 16 {
		return characterMediaSelection{}, ErrGenerationMode
	}
	card, err := resolveCanvasCharacterReference(resources.tx, resources.teamID, canvasID, metadata, false)
	if err != nil {
		return characterMediaSelection{}, err
	}
	definition, err := card.definitionProof()
	if err != nil {
		return characterMediaSelection{}, err
	}
	policy := storyboardString(metadata["characterVersionPolicy"])
	if policy == "" {
		policy = "current"
	}
	selection := characterMediaSelection{NodeID: nodeID, AssetID: card.Asset.ID, VersionID: card.Version.ID, Policy: policy, Definition: definition, Prompt: card.prompt()}
	if characterMediaMention.MatchString(selection.Prompt) || strings.Contains(selection.Prompt, "@[asset:") || strings.Contains(selection.Prompt, "@[skill:") || strings.Contains(selection.Prompt, "@技能") {
		return characterMediaSelection{}, ErrGenerationMode
	}
	repo := repository.New(resources.tx)
	images, err := repo.AssetRepresentations(card.Version.ID)
	if err != nil {
		return characterMediaSelection{}, err
	}
	var preferred *model.AssetRepresentation
	for _, role := range []string{"turnaround_sheet", "primary", "front", "side", "back"} {
		for i := range images {
			if images[i].Role == role && images[i].MediaType == "image" {
				preferred = &images[i]
				break
			}
		}
		if preferred != nil {
			break
		}
	}
	seen := map[string]bool{}
	add := func(image model.AssetRepresentation) error {
		if len(selection.Images) >= imageLimit || image.ResourceID == "" || seen[image.ResourceID] {
			return nil
		}
		item, err := resources.item(image.ResourceID, "image", image.Role, image.ID)
		if err != nil {
			return err
		}
		seen[image.ResourceID] = true
		selection.Images = append(selection.Images, item)
		return nil
	}
	if preferred != nil {
		if err := add(*preferred); err != nil {
			return characterMediaSelection{}, err
		}
	}
	for _, image := range images {
		if image.MediaType != "image" || (image.Role != "front" && image.Role != "side" && image.Role != "back" && image.Role != "turnaround_sheet") {
			continue
		}
		if err := add(image); err != nil {
			return characterMediaSelection{}, err
		}
	}
	if len(selection.Images) == 0 {
		return characterMediaSelection{}, ErrGenerationMode
	}
	if !includeVoice {
		return selection, nil
	}
	binding, err := repo.CharacterVoiceBinding(card.Version.ID)
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return selection, nil
	}
	if err != nil {
		return characterMediaSelection{}, err
	}
	profile, err := repo.VoiceProfileForUser(resources.teamID, binding.VoiceProfileID)
	if err != nil {
		return characterMediaSelection{}, canvasCharacterLookupError(err)
	}
	if profile.Status != "active" {
		return characterMediaSelection{}, ErrGenerationMode
	}
	selection.VoiceProfile, err = storyboardDigest([]any{profile.ID, profile.Name, profile.Provider, profile.VoiceKey, profile.Language, profile.Timbre, profile.Status, profile.SampleResourceID})
	if err != nil {
		return characterMediaSelection{}, err
	}
	selection.VoiceBinding, err = storyboardDigest([]any{binding.ID, binding.VoiceProfileID, binding.Instructions})
	if err != nil {
		return characterMediaSelection{}, err
	}
	if profile.SampleResourceID != "" {
		voice, err := resources.item(profile.SampleResourceID, "audio", "voice", binding.ID)
		if err != nil {
			return characterMediaSelection{}, err
		}
		selection.Voice = &voice
	}
	return selection, nil
}

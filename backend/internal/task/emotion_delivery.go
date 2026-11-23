package task

import (
	"bytes"
	"errors"
	"io"

	localasset "infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
)

const emotionImageReadLimit = 64 << 20

type remoteArtifactMedia interface {
	PersistRemoteArtifact(userID, mediaType, artifactURL, identity string) (*model.Resource, error)
}

type emotionDeliveryMedia struct {
	remoteArtifactMedia
	deps DeliveryMediaDeps
}

// WithEmotionComposition preserves normal artifact delivery while supporting
// durable post-processing for tasks that request an emotion composite.
func WithEmotionComposition(media remoteArtifactMedia, deps DeliveryMediaDeps) remoteArtifactMedia {
	return emotionDeliveryMedia{remoteArtifactMedia: media, deps: deps}
}

func (media emotionDeliveryMedia) CompositeEmotionArtifact(userID, generatedID, identity string, spec emotion.Spec) (*model.Resource, error) {
	return CompositeEmotionArtifact(media.deps, userID, generatedID, identity, spec)
}

func readEmotionImage(service *localasset.Service, userID, resourceID string) ([]byte, error) {
	resource, body, err := service.Open(userID, resourceID)
	if err != nil {
		return nil, err
	}
	defer body.Close()
	if resource.Kind != "image" || resource.Status != model.ResourceStatusReady || resource.Size <= 0 || resource.Size > emotionImageReadLimit {
		return nil, emotion.ErrInvalidImage
	}
	data, err := io.ReadAll(io.LimitReader(body, emotionImageReadLimit+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) != resource.Size || len(data) > emotionImageReadLimit {
		return nil, emotion.ErrInvalidImage
	}
	return data, nil
}

// CompositeEmotionArtifact persists a recoverable final output under a stable
// operation identity. No partial crop is published to the canvas on failure.
func CompositeEmotionArtifact(deps DeliveryMediaDeps, userID, generatedID, identity string, spec emotion.Spec) (*model.Resource, error) {
	if deps.Resources == nil {
		return nil, errors.New("generation media adapter is not initialized")
	}
	if err := spec.Validate(); err != nil {
		return nil, err
	}
	return deps.Resources.RecoverOwned(userID, identity, func() (localasset.RecoveredArtifact, error) {
		source, err := readEmotionImage(deps.Resources, userID, spec.SourceResourceID)
		if err != nil {
			return localasset.RecoveredArtifact{}, err
		}
		generated, err := readEmotionImage(deps.Resources, userID, generatedID)
		if err != nil {
			return localasset.RecoveredArtifact{}, err
		}
		result, err := emotion.Composite(source, generated, spec)
		if err != nil {
			return localasset.RecoveredArtifact{}, err
		}
		return localasset.RecoveredArtifact{Kind: "image", FileName: "emotion.png", MimeType: "image/png", Size: int64(len(result)), Width: spec.SourceWidth, Height: spec.SourceHeight, Body: bytes.NewReader(result)}, nil
	})
}

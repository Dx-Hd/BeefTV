package operations

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"strings"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
)

func (d *teamTextDomain) StoryboardResourceFingerprint(userID, resourceID, kind string) (string, error) {
	resource, content, err := d.TeamOwnedMediaDigest(context.Background(), userID, resourceID, kind, 512<<20)
	if err != nil {
		return "", err
	}
	fingerprint, err := generation.TeamWorkflowResourceFingerprint(*resource, content)
	if err != nil {
		return "", err
	}
	value, err := json.Marshal([]any{fingerprint, resource.DurationMs})
	if err != nil {
		return "", err
	}
	digest := sha256.Sum256(value)
	return hex.EncodeToString(digest[:]), nil
}

// TeamOwnedMediaDigest uses the bound repository for metadata and opens the
// corresponding local object without a second database connection.
func (d *teamTextDomain) TeamOwnedMediaDigest(ctx context.Context, userID, resourceID, kind string, maxBytes int64) (*model.Resource, [sha256.Size]byte, error) {
	var digest [sha256.Size]byte
	if err := ctx.Err(); err != nil {
		return nil, digest, err
	}
	resource, err := d.Domain.OwnedReadyResource(userID, resourceID)
	if err != nil || resource == nil || resource.UserID != userID || resource.Provider != "local" || resource.Kind != kind || resource.Size < 1 || resource.Size > maxBytes || !strings.HasPrefix(strings.ToLower(resource.MimeType), kind+"/") {
		return nil, digest, errors.New("团队素材不可用或无法确认内容")
	}
	host, ok := d.binder.Base.(interface{ ResourceService() *asset.Service })
	if !ok || host.ResourceService() == nil {
		return nil, digest, errors.New("无法确认团队素材内容")
	}
	stream, err := host.ResourceService().OpenOwnedRange(userID, resource, "")
	if err != nil {
		return nil, digest, err
	}
	defer stream.Body.Close()
	if stream.ContentLength != resource.Size {
		return nil, digest, errors.New("团队素材内容大小已变化")
	}
	hash := sha256.New()
	written, err := io.Copy(hash, io.LimitReader(teamMediaDigestReader{ctx, stream.Body}, resource.Size+1))
	if err != nil || written != resource.Size {
		return nil, digest, errors.New("团队素材内容无法确认")
	}
	copy(digest[:], hash.Sum(nil))
	return resource, digest, nil
}

type teamMediaDigestReader struct {
	ctx  context.Context
	body io.Reader
}

func (r teamMediaDigestReader) Read(p []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.body.Read(p)
}

package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"image/png"
	"io"
	"mime"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/model"
)

type characterReferenceReader struct{ *bytes.Reader }

func (characterReferenceReader) Close() error { return nil }

func characterReferenceMatches(ref model.TeamMediaCharacterReference, source io.ReaderAt, size int64, contentType string) bool {
	expectedMIME, _, err := mime.ParseMediaType(ref.MIME)
	actualMIME, _, actualErr := mime.ParseMediaType(contentType)
	if err != nil || actualErr != nil || beeftv.NormalizeReferenceMIME(ref.Kind, expectedMIME) != beeftv.NormalizeReferenceMIME(ref.Kind, actualMIME) || size <= 0 || size != ref.Bytes {
		return false
	}
	hash := sha256.New()
	read, err := io.Copy(hash, io.NewSectionReader(source, 0, size))
	return err == nil && read == size && hex.EncodeToString(hash.Sum(nil)) == ref.SHA256
}

// Character references are frozen before any network upload. The immutable
// source must match the charge; the uploader may derive a PNG from that source.
func protectTeamCharacterUploads(ctx context.Context, client *beeftv.MediaClient, input Input, refs []beeftv.LocalMediaReference) error {
	runtime, _ := RuntimeFromContext(ctx)
	check, ok := runtime.ManagedMedia.(TeamMediaCharacterUploadPort)
	if !ok || check == nil {
		if input.TeamCharacterContext != nil {
			return errTeamPricingMismatch
		}
		return nil
	}
	if err := check.ValidateTeamMediaCharacterUpload(ctx, input.TeamCharacterContext); err != nil {
		return err
	}
	if input.TeamCharacterContext == nil {
		return nil
	}
	expectedRefs := input.TeamCharacterContext.References
	roles := make([]string, len(expectedRefs))
	for i := range roles {
		roles[i] = "reference"
	}
	if input.Mode == "video" && input.Metadata["videoEditOperation"] != nil {
		plan, err := TeamVideoFrameInputPlan(input)
		if err != nil {
			return errTeamPricingMismatch
		}
		byID := make(map[string]model.TeamMediaCharacterReference, len(expectedRefs))
		for _, ref := range expectedRefs {
			if _, exists := byID[ref.NodeID]; exists {
				return errTeamPricingMismatch
			}
			byID[ref.NodeID] = ref
		}
		expectedRefs, roles = nil, nil
		for _, item := range plan.References {
			ref, ok := byID[item.NodeID]
			if !ok || ref.Kind != item.Kind || ref.StorageKey != item.StorageKey {
				return errTeamPricingMismatch
			}
			expectedRefs = append(expectedRefs, ref)
			roles = append(roles, item.Role)
		}
	}
	if client == nil || len(refs) != len(expectedRefs) || (len(refs) > 0 && client.Open == nil) {
		return errTeamPricingMismatch
	}
	if len(refs) == 0 {
		return nil
	}
	byKey := make(map[string]model.TeamMediaCharacterReference, len(refs))
	byKind := map[string][]model.TeamMediaCharacterReference{}
	for i, ref := range refs {
		expected := expectedRefs[i]
		if ref.Kind != expected.Kind || ref.StorageKey != expected.StorageKey || ref.Role != roles[i] || ref.URL != "" || ref.DataURL != "" || ref.MIME != expected.MIME || expected.Bytes <= 0 || expected.Bytes > 64<<20 {
			return errTeamPricingMismatch
		}
		if previous, exists := byKey[expected.StorageKey]; exists && (previous.SHA256 != expected.SHA256 || previous.Bytes != expected.Bytes || previous.MIME != expected.MIME || previous.Kind != expected.Kind) {
			return errTeamPricingMismatch
		}
		byKey[expected.StorageKey] = expected
		byKind[expected.Kind] = append(byKind[expected.Kind], expected)
	}
	open := client.Open
	client.Open = func(readCtx context.Context, key string) (io.ReadCloser, string, int64, error) {
		if err := check.ValidateTeamMediaCharacterUpload(readCtx, input.TeamCharacterContext); err != nil {
			return nil, "", 0, err
		}
		expected, exists := byKey[key]
		if !exists {
			return nil, "", 0, errTeamPricingMismatch
		}
		body, contentType, _, err := open(readCtx, key)
		if err != nil {
			return nil, "", 0, err
		}
		defer body.Close()
		data, err := io.ReadAll(io.LimitReader(body, expected.Bytes+1))
		if err != nil || !characterReferenceMatches(expected, bytes.NewReader(data), int64(len(data)), contentType) {
			return nil, "", 0, errTeamPricingMismatch
		}
		return characterReferenceReader{bytes.NewReader(data)}, contentType, int64(len(data)), nil
	}
	inspect := client.InspectReference
	client.InspectReference = func(readCtx context.Context, ref beeftv.LocalMediaReference, actual beeftv.ReferenceInspection) error {
		if err := check.ValidateTeamMediaCharacterUpload(readCtx, input.TeamCharacterContext); err != nil {
			return err
		}
		meta := beeftv.UploadMetaFromContext(readCtx)
		items := byKind[meta.Kind]
		if meta.Kind != ref.Kind || meta.Index < 1 || meta.Index > len(items) {
			return errTeamPricingMismatch
		}
		expected := items[meta.Index-1]
		if ref.StorageKey != expected.StorageKey || beeftv.NormalizeReferenceMIME(expected.Kind, expected.MIME) != actual.OriginalMIME {
			return errTeamPricingMismatch
		}
		if actual.Transcoded {
			if ref.Kind != "image" || actual.MIME != "image/png" || actual.Bytes <= 0 {
				return errTeamPricingMismatch
			}
			if _, err := png.DecodeConfig(io.NewSectionReader(actual.Source, 0, actual.Bytes)); err != nil {
				return errTeamPricingMismatch
			}
		} else if !characterReferenceMatches(expected, actual.Source, actual.Bytes, actual.MIME) {
			return errTeamPricingMismatch
		}
		if inspect != nil {
			return inspect(readCtx, ref, actual)
		}
		return nil
	}
	return nil
}

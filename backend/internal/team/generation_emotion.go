package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"strings"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

const emotionSourceLimit = 64 << 20

type emotionDraft struct {
	SourceNodeID    string            `json:"sourceNodeId"`
	CropNodeID      string            `json:"cropNodeId"`
	CharacterNodeID string            `json:"characterNodeId"`
	EditMode        string            `json:"editMode"`
	SourceWidth     int               `json:"sourceWidth"`
	SourceHeight    int               `json:"sourceHeight"`
	Region          emotion.Rectangle `json:"editRegion"`
	Face            emotion.Rectangle `json:"faceBox"`
}

type emotionInspection struct {
	CanvasRevision int64
	Draft          emotionDraft
	Spec           emotion.Spec
}

func selectEmotion(document map[string]any, nodeID string) (*emotionDraft, string, error) {
	items, _ := document["nodes"].([]any)
	var node, source map[string]any
	for _, item := range items {
		candidate, _ := item.(map[string]any)
		if candidate["id"] == nodeID {
			if node != nil {
				return nil, "", ErrInvalid
			}
			node = candidate
		}
	}
	metadata, _ := node["metadata"].(map[string]any)
	value, present := metadata["emotionEdit"]
	if !present {
		return nil, "", nil
	}
	encoded, err := json.Marshal(value)
	if err != nil {
		return nil, "", ErrGenerationMode
	}
	var draft emotionDraft
	if json.Unmarshal(encoded, &draft) != nil || node["type"] != "image" || draft.SourceNodeID == "" || draft.CropNodeID == "" || draft.CharacterNodeID == "" || draft.SourceNodeID == nodeID || draft.CropNodeID == nodeID || draft.CharacterNodeID == nodeID || draft.CropNodeID == draft.CharacterNodeID || draft.SourceNodeID == draft.CropNodeID || draft.SourceNodeID == draft.CharacterNodeID || (draft.EditMode != "provider-mask" && draft.EditMode != "local-composite") {
		return nil, "", ErrGenerationMode
	}
	for _, item := range items {
		candidate, _ := item.(map[string]any)
		if candidate["id"] == draft.SourceNodeID {
			if source != nil {
				return nil, "", ErrInvalid
			}
			source = candidate
		}
	}
	sourceMetadata, _ := source["metadata"].(map[string]any)
	key, _ := sourceMetadata["storageKey"].(string)
	if source["type"] != "image" || !strings.HasPrefix(key, "resource:") || len(key) == len("resource:") {
		return nil, "", ErrGenerationMode
	}
	return &draft, strings.TrimPrefix(key, "resource:"), nil
}

func (g *Generation) preinspectEmotion(token, canvasID, nodeID string) (*emotionInspection, error) {
	canvasID, nodeID = strings.TrimSpace(canvasID), strings.TrimSpace(nodeID)
	if canvasID == "" || nodeID == "" || len(canvasID) > 80 || len(nodeID) > 80 {
		return nil, ErrInvalid
	}
	member, err := generationMember(g.db, token)
	if err != nil {
		return nil, err
	}
	domain := g.binder.BindDomain(g.db)
	raw, err := domain.UserCanvasProject(member.TeamID, canvasID)
	if err != nil {
		return nil, err
	}
	var document map[string]any
	if json.Unmarshal(raw, &document) != nil {
		return nil, ErrInvalid
	}
	draft, resourceID, err := selectEmotion(document, nodeID)
	if err != nil || draft == nil {
		return nil, err
	}
	var header struct {
		Revision int64 `json:"revision"`
	}
	if json.Unmarshal(raw, &header) != nil || header.Revision <= 0 {
		return nil, ErrInvalid
	}
	var resource model.Resource
	if err := g.db.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, member.TeamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, ErrGenerationMode
		}
		return nil, err
	}
	if resource.Size <= 0 || resource.Size > emotionSourceLimit {
		return nil, ErrGenerationMode
	}
	opener, ok := domain.(operations.MediaSourceOpener)
	if !ok {
		return nil, ErrGenerationMode
	}
	reader, err := opener.OpenMediaResource(context.Background(), member.TeamID, resourceID)
	if err != nil {
		return nil, err
	}
	data, readErr := io.ReadAll(io.LimitReader(reader, emotionSourceLimit+1))
	closeErr := reader.Close()
	if readErr != nil || closeErr != nil || int64(len(data)) != resource.Size || len(data) > emotionSourceLimit {
		return nil, ErrGenerationChanged
	}
	width, height, digest, err := emotion.InspectSource(data)
	if err != nil || width != draft.SourceWidth || height != draft.SourceHeight {
		return nil, ErrGenerationMode
	}
	spec := emotion.Spec{SourceResourceID: resourceID, SourceSHA256: digest, SourceBytes: int64(len(data)), SourceWidth: width, SourceHeight: height, Region: draft.Region, Face: draft.Face}
	if spec.Validate() != nil {
		return nil, ErrGenerationMode
	}
	return &emotionInspection{CanvasRevision: header.Revision, Draft: *draft, Spec: spec}, nil
}

func (g *Generation) findGenerationReceipt(token, operationID, requestHash string) (model.TeamGenerationCharge, bool, error) {
	member, err := generationMember(g.db, token)
	if err != nil {
		return model.TeamGenerationCharge{}, false, err
	}
	var charge model.TeamGenerationCharge
	err = g.db.Where("team_id = ? AND operation_id = ?", member.TeamID, operationID).First(&charge).Error
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return model.TeamGenerationCharge{}, false, nil
	}
	if err != nil {
		return model.TeamGenerationCharge{}, false, err
	}
	if charge.MemberID != member.ID || charge.RequestHash != requestHash {
		return model.TeamGenerationCharge{}, false, ErrPointOperationConflict
	}
	return charge, true, nil
}

// verifyEmotion repeats only the bounded digest check inside the reservation;
// full image decoding and other expensive work stay outside the transaction.
func (g *Generation) verifyEmotion(tx *gorm.DB, member model.TeamMember, document map[string]any, revision int64, target *operations.GenerationTarget, verified *emotionInspection) error {
	draft, resourceID, err := selectEmotion(document, target.NodeID)
	if err != nil {
		return err
	}
	if draft == nil {
		if verified != nil {
			return ErrGenerationChanged
		}
		return nil
	}
	if verified == nil || verified.CanvasRevision != revision || *draft != verified.Draft || resourceID != verified.Spec.SourceResourceID || target.Kind != "image" || len(target.ReferenceNodeIDs) != 2 || ((draft.EditMode == "provider-mask") != (target.MaskNodeID != "")) {
		return ErrGenerationChanged
	}
	if !((target.ReferenceNodeIDs[0] == draft.CropNodeID && target.ReferenceNodeIDs[1] == draft.CharacterNodeID) || (target.ReferenceNodeIDs[1] == draft.CropNodeID && target.ReferenceNodeIDs[0] == draft.CharacterNodeID)) {
		return ErrGenerationMode
	}
	// The crop is the edit target; the character is only an identity reference.
	target.ReferenceNodeIDs = []string{draft.CropNodeID, draft.CharacterNodeID}
	var sourceAssetID string
	items, _ := document["nodes"].([]any)
	for _, item := range items {
		node, _ := item.(map[string]any)
		if node["id"] == draft.SourceNodeID {
			metadata, _ := node["metadata"].(map[string]any)
			sourceAssetID, _ = metadata["assetId"].(string)
		}
	}
	var sourceAsset model.Asset
	if strings.TrimSpace(sourceAssetID) == "" || tx.Where("id = ? AND user_id = ?", sourceAssetID, member.TeamID).First(&sourceAsset).Error != nil {
		return ErrGenerationChanged
	}
	if _, ok := assets.DocumentReferencedIDs(sourceAsset.PayloadJSON, map[string]struct{}{resourceID: {}})[resourceID]; !ok {
		return ErrGenerationChanged
	}
	var resource model.Resource
	if err := tx.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, member.TeamID, "image", model.ResourceStatusReady).First(&resource).Error; err != nil || resource.Size != verified.Spec.SourceBytes {
		return ErrGenerationChanged
	}
	opener, ok := g.binder.BindDomain(tx).(operations.MediaSourceOpener)
	if !ok {
		return ErrGenerationMode
	}
	body, err := opener.OpenMediaResource(context.Background(), member.TeamID, resourceID)
	if err != nil {
		return err
	}
	hash := sha256.New()
	size, hashErr := io.Copy(hash, io.LimitReader(body, verified.Spec.SourceBytes+1))
	closeErr := body.Close()
	if hashErr != nil || closeErr != nil || size != verified.Spec.SourceBytes || hex.EncodeToString(hash.Sum(nil)) != verified.Spec.SourceSHA256 {
		return ErrGenerationChanged
	}
	if target.Metadata == nil {
		target.Metadata = make(map[string]any)
	}
	target.Metadata["emotionComposite"] = verified.Spec
	return nil
}

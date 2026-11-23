package team

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/topaz"

	"gorm.io/gorm"
)

type UpscaleTarget struct {
	CanvasID        string `json:"canvasId"`
	ProcessorNodeID string `json:"processorNodeId"`
	SourceNodeID    string `json:"sourceNodeId"`
	OutputNodeID    string `json:"outputNodeId"`
}

type UpscaleQuote struct {
	UpscaleTarget
	CanvasRevision int64               `json:"canvasRevision"`
	ModelKey       string              `json:"modelKey"`
	Pricing        points.UpscaleQuote `json:"pricing"`
	QuoteHash      string              `json:"quoteHash"`
}

type UpscaleRequest struct {
	UpscaleTarget
	OperationID    string `json:"operationId"`
	CanvasRevision int64  `json:"canvasRevision"`
	RateRevision   int64  `json:"rateRevision"`
	QuoteHash      string `json:"quoteHash"`
}

type upscaleInspection struct {
	quote    UpscaleQuote
	resource model.Resource
	facts    generation.TeamUpscaleSourceFacts
}

func (g *Generation) UpscaleCapabilities(token string) (map[string]any, error) {
	member, err := authenticate(g.db, token)
	if err != nil {
		return nil, err
	}
	if _, err := authorize(g.db, member.TeamID, Principal{MemberID: member.ID}, RoleAdmin, RoleEditor, RoleViewer); err != nil {
		return nil, err
	}
	return map[string]any{"modes": topaz.Modes(), "supportedSourceTypes": []string{"image/png", "image/jpeg", "image/webp", "video/mp4", "video/webm"}, "videoAvailable": true}, nil
}

func (g *Generation) QuoteUpscale(ctx context.Context, token string, target UpscaleTarget) (UpscaleQuote, error) {
	var result UpscaleQuote
	db := g.db.WithContext(ctx)
	member, err := generationMember(db, token)
	if err != nil {
		return result, err
	}
	verified, err := g.inspectUpscale(ctx, db, member, target, nil)
	if err != nil {
		return result, err
	}
	err = db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		inspection, err := g.inspectUpscale(ctx, tx, member, target, &verified)
		if err != nil {
			return err
		}
		result = inspection.quote
		return nil
	})
	return result, err
}

func (g *Generation) inspectUpscale(ctx context.Context, tx *gorm.DB, member model.TeamMember, target UpscaleTarget, verified *upscaleInspection) (upscaleInspection, error) {
	var result upscaleInspection
	ids := []string{target.CanvasID, target.ProcessorNodeID, target.SourceNodeID, target.OutputNodeID}
	for _, id := range ids {
		if id == "" || id != strings.TrimSpace(id) || len(id) > 80 || strings.IndexFunc(id, unicode.IsControl) >= 0 {
			return result, ErrInvalid
		}
	}
	if target.ProcessorNodeID == target.SourceNodeID || target.ProcessorNodeID == target.OutputNodeID || target.SourceNodeID == target.OutputNodeID {
		return result, ErrInvalid
	}
	domain := g.binder.BindDomain(tx)
	raw, err := domain.UserCanvasProject(member.TeamID, target.CanvasID)
	if err != nil {
		return result, err
	}
	var document struct {
		Revision int64 `json:"revision"`
		Nodes    []struct {
			ID       string                     `json:"id"`
			Type     string                     `json:"type"`
			Metadata map[string]json.RawMessage `json:"metadata"`
		} `json:"nodes"`
		Connections []struct {
			From string `json:"fromNodeId"`
			To   string `json:"toNodeId"`
		} `json:"connections"`
	}
	if json.Unmarshal(raw, &document) != nil || document.Revision <= 0 {
		return result, ErrInvalid
	}
	var processor, source, output int = -1, -1, -1
	for index, node := range document.Nodes {
		switch node.ID {
		case target.ProcessorNodeID:
			if processor != -1 {
				return result, ErrInvalid
			}
			processor = index
		case target.SourceNodeID:
			if source != -1 {
				return result, ErrInvalid
			}
			source = index
		case target.OutputNodeID:
			if output != -1 {
				return result, ErrInvalid
			}
			output = index
		}
	}
	if processor < 0 || source < 0 || output < 0 || document.Nodes[processor].Type != "upscale" {
		return result, generation.ErrTeamUpscaleSource
	}
	mediaType := document.Nodes[source].Type
	if (mediaType != "image" && mediaType != "video") || document.Nodes[output].Type != mediaType {
		return result, generation.ErrTeamUpscaleSource
	}
	inputEdges, outputEdges := 0, 0
	for _, edge := range document.Connections {
		if edge.From == target.SourceNodeID && edge.To == target.ProcessorNodeID {
			inputEdges++
		}
		if edge.To == target.OutputNodeID {
			if edge.From != target.ProcessorNodeID {
				return result, ErrGenerationMode
			}
			outputEdges++
		}
	}
	if inputEdges != 1 || outputEdges != 1 {
		return result, ErrGenerationMode
	}
	stringField := func(metadata map[string]json.RawMessage, name string) string {
		var value string
		_ = json.Unmarshal(metadata[name], &value)
		return value
	}
	sourceMeta, outputMeta := document.Nodes[source].Metadata, document.Nodes[output].Metadata
	if status := stringField(sourceMeta, "status"); status == "loading" || status == "error" {
		return result, ErrGenerationMode
	}
	for _, name := range []string{"content", "storageKey", "taskId", "taskClientOperationId", "generationSubmissionState"} {
		if stringField(outputMeta, name) != "" {
			return result, ErrGenerationMode
		}
	}
	if status := stringField(outputMeta, "status"); status == "loading" {
		return result, ErrGenerationMode
	}
	key := stringField(sourceMeta, "storageKey")
	if !strings.HasPrefix(key, "resource:") || len(key) <= len("resource:") {
		return result, ErrGenerationMode
	}
	resourceID := strings.TrimPrefix(key, "resource:")
	if err := tx.Where("id = ? AND user_id = ? AND kind = ? AND status = ?", resourceID, member.TeamID, mediaType, model.ResourceStatusReady).First(&result.resource).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return result, ErrGenerationMode
		}
		return result, err
	}
	var settings struct {
		ChannelID string  `json:"channelId"`
		Scale     float64 `json:"scale"`
		Image     struct {
			Mode                string `json:"mode"`
			Model               string `json:"model"`
			OutputFormat        string `json:"outputFormat"`
			EnhancementStrength string `json:"enhancementStrength"`
		} `json:"image"`
		Video struct {
			Mode  string `json:"mode"`
			Model string `json:"model"`
		} `json:"video"`
	}
	if json.Unmarshal(document.Nodes[processor].Metadata["upscale"], &settings) != nil {
		return result, ErrGenerationMode
	}
	request := topaz.Request{ResourceID: resourceID, ChannelID: settings.ChannelID, Scale: settings.Scale, Mode: settings.Image.Mode, Model: settings.Image.Model, OutputFormat: settings.Image.OutputFormat, EnhancementStrength: settings.Image.EnhancementStrength}
	if mediaType == "video" {
		request.Mode, request.Model, request.OutputFormat, request.EnhancementStrength = settings.Video.Mode, settings.Video.Model, "mp4", ""
	}
	if request.OutputFormat == "" || topaz.Validate(request, mediaType) != nil {
		return result, ErrGenerationMode
	}
	var facts generation.TeamUpscaleSourceFacts
	if verified != nil {
		previous := verified.resource
		if previous.ID != result.resource.ID || previous.UserID != member.TeamID || previous.Kind != result.resource.Kind || previous.MimeType != result.resource.MimeType || previous.Status != result.resource.Status {
			return result, ErrGenerationChanged
		}
		facts = verified.facts
		opener, ok := domain.(operations.MediaSourceOpener)
		if !ok {
			return result, ErrGenerationMode
		}
		body, err := opener.OpenMediaResource(ctx, member.TeamID, resourceID)
		if err != nil {
			return result, err
		}
		hash := sha256.New()
		size, hashErr := io.Copy(hash, io.LimitReader(body, facts.Size+1))
		closeErr := body.Close()
		if hashErr != nil || closeErr != nil || ctx.Err() != nil || size != facts.Size || hex.EncodeToString(hash.Sum(nil)) != facts.SHA256 {
			return result, ErrGenerationChanged
		}
	} else {
		opener, ok := domain.(operations.MediaSourceOpener)
		if !ok {
			return result, ErrGenerationMode
		}
		body, err := opener.OpenMediaResource(ctx, member.TeamID, resourceID)
		if err != nil {
			return result, err
		}
		var inspectErr error
		facts, inspectErr = generation.InspectTeamUpscaleSource(ctx, result.resource.Kind, result.resource.MimeType, body)
		body.Close()
		if inspectErr != nil {
			return result, inspectErr
		}
	}
	price, err := points.New(tx).QuoteUpscale(points.UpscaleTarget{MediaType: mediaType, Mode: request.Mode, Model: request.Model, Scale: int(request.Scale), OutputFormat: request.OutputFormat, SourceWidth: facts.Width, SourceHeight: facts.Height, DurationMs: facts.DurationMs})
	if err != nil {
		return result, err
	}
	value := struct {
		TeamID, MemberID string
		Target           UpscaleTarget
		CanvasRevision   int64
		Pricing          points.UpscaleQuote
		SourceSHA256     string
		SourceSize       int64
	}{member.TeamID, member.ID, target, document.Revision, price, facts.SHA256, facts.Size}
	encoded, err := json.Marshal(value)
	if err != nil {
		return result, err
	}
	digest := sha256.Sum256(encoded)
	result.facts = facts
	result.quote = UpscaleQuote{UpscaleTarget: target, CanvasRevision: document.Revision, ModelKey: beeftv.ChannelID + "::" + topaz.ModelID(price.Model), Pricing: price, QuoteHash: hex.EncodeToString(digest[:])}
	return result, nil
}

func (g *Generation) UpscaleByOperation(token, operationID string) (model.TeamGenerationCharge, error) {
	var charge model.TeamGenerationCharge
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		if err := tx.Where("team_id = ? AND operation_id = ? AND kind = ?", member.TeamID, operationID, "upscale").First(&charge).Error; err != nil {
			return err
		}
		if member.Role != RoleAdmin && member.ID != charge.MemberID {
			return ErrForbidden
		}
		return nil
	})
	return charge, err
}

func (g *Generation) RecoverUpscale(ctx context.Context, token, taskID string) (GenerationStatus, error) {
	member, charge, err := g.authorizedTask(token, taskID)
	if err != nil {
		return GenerationStatus{}, err
	}
	if charge.Kind != "upscale" {
		return GenerationStatus{}, ErrGenerationMode
	}
	recovery, ok := g.binder.BindDomain(nil).(operations.TeamUpscaleRecovery)
	if !ok {
		return GenerationStatus{}, ErrGenerationMode
	}
	if _, err := recovery.RecoverTeamUpscale(ctx, member.TeamID, taskID); err != nil {
		return GenerationStatus{}, err
	}
	return g.StatusByTask(token, taskID)
}

func (g *Generation) SubmitUpscale(ctx context.Context, token string, request UpscaleRequest) (model.TeamGenerationCharge, bool, error) {
	var charge model.TeamGenerationCharge
	if request.OperationID == "" || request.OperationID != strings.TrimSpace(request.OperationID) || len(request.OperationID) > 128 || strings.IndexFunc(request.OperationID, unicode.IsControl) >= 0 || request.CanvasRevision < 1 || request.RateRevision < 1 || len(request.QuoteHash) != 64 {
		return charge, false, ErrInvalid
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return charge, false, err
	}
	digest := sha256.Sum256(encoded)
	requestHash := hex.EncodeToString(digest[:])
	lookupReplay := func() (bool, error) {
		found := false
		err := g.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
			member, err := generationMember(tx, token)
			if err != nil {
				return err
			}
			var existing model.TeamGenerationCharge
			err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&existing).Error
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil
			}
			if err != nil {
				return err
			}
			if existing.MemberID != member.ID || existing.RequestHash != requestHash || existing.Kind != "upscale" {
				return ErrPointOperationConflict
			}
			charge, found = existing, true
			return nil
		})
		return found, err
	}
	found, err := lookupReplay()
	if err != nil || found {
		return charge, found, err
	}
	db := g.db.WithContext(ctx)
	member, err := generationMember(db, token)
	var verified upscaleInspection
	if err == nil {
		verified, err = g.inspectUpscale(ctx, db, member, request.UpscaleTarget, nil)
	}
	if err == nil {
		quote := verified.quote
		if quote.CanvasRevision != request.CanvasRevision || quote.Pricing.RateRevision != request.RateRevision || quote.QuoteHash != request.QuoteHash {
			err = ErrGenerationChanged
		}
	}
	if err != nil {
		if found, lookupErr := lookupReplay(); lookupErr != nil || found {
			return charge, found, lookupErr
		}
		return charge, false, err
	}
	replayed := false
	err = g.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		return g.reserveUpscaleTx(ctx, tx, member, request, requestHash, &verified, &charge, &replayed)
	})
	return charge, replayed, err
}

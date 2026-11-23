package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	_ "image/png"
	"io"
	"strings"

	"infinite-canvas/backend/internal/assets"
	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/modelcatalog"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/repository"

	_ "golang.org/x/image/webp"
	"gorm.io/gorm"
)

type ArtCritiqueStageRequest struct {
	OperationID     string          `json:"operationId"`
	CanvasID        string          `json:"canvasId"`
	CanvasRevision  int64           `json:"canvasRevision"`
	NodeID          string          `json:"nodeId"`
	SourceNodeID    string          `json:"sourceNodeId"`
	ModelKey        string          `json:"modelKey"`
	Stage           string          `json:"stage"`
	System          string          `json:"system"`
	Text            string          `json:"text"`
	Tool            json.RawMessage `json:"tool"`
	MaxOutputTokens int             `json:"maxOutputTokens"`
}

type ArtCritiqueStageQuote struct {
	OperationID    string                  `json:"operationId"`
	CanvasID       string                  `json:"canvasId"`
	CanvasRevision int64                   `json:"canvasRevision"`
	NodeID         string                  `json:"nodeId"`
	SourceNodeID   string                  `json:"sourceNodeId"`
	ResourceID     string                  `json:"resourceId"`
	ContentSHA256  string                  `json:"contentSha256"`
	ConfigRevision int64                   `json:"configRevision"`
	Pricing        points.ArtCritiqueQuote `json:"pricing"`
	Confirmation   string                  `json:"confirmation"`
}

type artCritiquePrepared struct {
	wire        []byte
	config      generation.Config
	resourceID  string
	contentSHA  string
	imageBytes  int64
	imagePixels int64
	stage       string
}

type artCritiqueTool struct {
	Type     string `json:"type"`
	Function struct {
		Name        string         `json:"name"`
		Description string         `json:"description"`
		Strict      *bool          `json:"strict"`
		Parameters  map[string]any `json:"parameters"`
	} `json:"function"`
}

type artCritiqueCanvasNode struct {
	ID       string `json:"id"`
	Type     string `json:"type"`
	Metadata struct {
		StorageKey     string `json:"storageKey"`
		Content        string `json:"content"`
		PreviewContent string `json:"previewContent"`
	} `json:"metadata"`
}

func artCritiqueDigest(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func artCritiqueRunID(operationID, stage string) string {
	suffix := ":" + stage
	if stage == "" || !strings.HasSuffix(operationID, suffix) {
		return ""
	}
	runID := strings.TrimSuffix(operationID, suffix)
	if !workflowIdentifier(runID, 80) {
		return ""
	}
	return runID
}

func artCritiqueSource(raw []byte, nodeID, sourceID string, expectedRevision int64) (string, error) {
	var doc struct {
		Revision    int64                   `json:"revision"`
		Nodes       []artCritiqueCanvasNode `json:"nodes"`
		Connections []struct {
			From string `json:"fromNodeId"`
			To   string `json:"toNodeId"`
		} `json:"connections"`
	}
	if json.Unmarshal(raw, &doc) != nil || doc.Revision < 1 || doc.Revision != expectedRevision || len(doc.Nodes) > 10000 || len(doc.Connections) > 50000 {
		return "", ErrGenerationChanged
	}
	nodes := make(map[string]artCritiqueCanvasNode, len(doc.Nodes))
	for _, node := range doc.Nodes {
		if node.ID == "" || nodes[node.ID].ID != "" {
			return "", ErrGenerationChanged
		}
		nodes[node.ID] = node
	}
	if target, ok := nodes[nodeID]; !ok || target.Type != "ai-art-critique" {
		return "", ErrGenerationMode
	}
	var source artCritiqueCanvasNode
	count := 0
	for _, edge := range doc.Connections {
		if edge.To != nodeID {
			continue
		}
		node, ok := nodes[edge.From]
		if !ok || node.Type != "image" || (node.Metadata.StorageKey == "" && node.Metadata.Content == "" && node.Metadata.PreviewContent == "") {
			continue
		}
		count++
		source = node
	}
	resourceID := assets.ResourceID(source.Metadata.StorageKey)
	if count != 1 || source.ID != sourceID || resourceID == "" || source.Metadata.StorageKey != "resource:"+resourceID {
		return "", ErrGenerationMode
	}
	return resourceID, nil
}

func artCritiqueParseTool(raw json.RawMessage, stage string) (artCritiqueTool, error) {
	var tool artCritiqueTool
	if len(raw) == 0 || len(raw) > 1<<20 {
		return tool, ErrInvalid
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	decoder.UseNumber()
	if decoder.Decode(&tool) != nil || decoder.Decode(&struct{}{}) != io.EOF || tool.Type != "function" || tool.Function.Name != stage || tool.Function.Strict == nil || !*tool.Function.Strict || tool.Function.Parameters == nil || tool.Function.Parameters["type"] != "object" {
		return artCritiqueTool{}, ErrInvalid
	}
	return tool, nil
}

func (s *CanvasWorkspace) artCritiqueImage(tx *gorm.DB, teamID, resourceID string) ([]byte, string, int64, error) {
	var resource model.Resource
	if err := tx.Where("id = ? AND user_id = ? AND kind = ? AND status = ? AND provider = ?", resourceID, teamID, "image", model.ResourceStatusReady, "local").First(&resource).Error; err != nil {
		if errors.Is(err, gorm.ErrRecordNotFound) {
			return nil, "", 0, ErrGenerationChanged
		}
		return nil, "", 0, err
	}
	if s.resources == nil || resource.Size < 1 || resource.Size > 64<<20 {
		return nil, "", 0, ErrGenerationMode
	}
	stream, err := s.resources.OpenOwnedRange(teamID, &resource, "")
	if err != nil {
		return nil, "", 0, ErrGenerationChanged
	}
	defer stream.Body.Close()
	if stream.ContentLength != resource.Size {
		return nil, "", 0, ErrGenerationChanged
	}
	data, err := io.ReadAll(io.LimitReader(stream.Body, resource.Size+1))
	if err != nil || int64(len(data)) != resource.Size {
		return nil, "", 0, ErrGenerationChanged
	}
	cfg, format, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || cfg.Width < 1 || cfg.Height < 1 || cfg.Width > 32768 || cfg.Height > 32768 {
		return nil, "", 0, ErrGenerationMode
	}
	mime := map[string]string{"png": "image/png", "jpeg": "image/jpeg", "gif": "image/gif", "webp": "image/webp"}[format]
	if mime == "" {
		return nil, "", 0, ErrGenerationMode
	}
	return data, mime, int64(cfg.Width) * int64(cfg.Height), nil
}

func validArtCritiqueRequest(request ArtCritiqueStageRequest) bool {
	return workflowIdentifier(request.OperationID, 128) && artCritiqueRunID(request.OperationID, request.Stage) != "" && workflowIdentifier(request.CanvasID, 80) && workflowIdentifier(request.NodeID, 80) && workflowIdentifier(request.SourceNodeID, 80) && request.CanvasRevision >= 1 && request.MaxOutputTokens >= 1 && strings.TrimSpace(request.System) != "" && strings.TrimSpace(request.Text) != "" && len(request.System)+len(request.Text)+len(request.Tool) <= 1<<20
}

func (s *CanvasWorkspace) QuoteArtCritiqueStage(token string, g *Generation, request ArtCritiqueStageRequest) (ArtCritiqueStageQuote, error) {
	if s == nil || s.db == nil || s.canvas == nil || g == nil || g.binder == nil || !validArtCritiqueRequest(request) {
		return ArtCritiqueStageQuote{}, ErrInvalid
	}
	var quote ArtCritiqueStageQuote
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var inner error
		quote, _, inner = s.prepareArtCritiqueStage(tx, member, g, request)
		return inner
	})
	return quote, err
}

func (s *CanvasWorkspace) prepareArtCritiqueStage(tx *gorm.DB, member model.TeamMember, g *Generation, request ArtCritiqueStageRequest) (ArtCritiqueStageQuote, artCritiquePrepared, error) {
	var empty artCritiquePrepared
	if !validArtCritiqueContract(request) {
		return ArtCritiqueStageQuote{}, empty, ErrInvalid
	}
	tool, err := artCritiqueParseTool(request.Tool, request.Stage)
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	doc, err := s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(member.TeamID, request.CanvasID)
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	resourceID, err := artCritiqueSource(doc, request.NodeID, request.SourceNodeID, request.CanvasRevision)
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	if err := validateArtCritiquePrompt(tx, member, request, doc, "open"); err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	imageBytes, mime, pixels, err := s.artCritiqueImage(tx, member.TeamID, resourceID)
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	domain, ok := g.binder.BindDomain(tx).(interface {
		TeamTextModel(string) (generation.Config, int64, error)
	})
	if !ok {
		return ArtCritiqueStageQuote{}, empty, ErrGenerationMode
	}
	config, configRevision, err := domain.TeamTextModel(request.ModelKey)
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	channel, modelID := modelcatalog.SplitModelKey(request.ModelKey)
	if channel == "" || modelID == "" || config.Model != modelID || (config.ChannelID != "" && config.ChannelID != channel) || config.InterfaceType != string(model.ChannelInterfaceChatCompletion) || configRevision < 0 {
		return ArtCritiqueStageQuote{}, empty, ErrGenerationMode
	}
	dataURL := "data:" + mime + ";base64," + base64.StdEncoding.EncodeToString(imageBytes)
	wire, err := json.Marshal(map[string]any{
		"model": modelID, "stream": false, "n": 1, "max_tokens": request.MaxOutputTokens,
		"messages": []any{map[string]any{"role": "system", "content": request.System}, map[string]any{"role": "user", "content": []any{map[string]any{"type": "text", "text": request.Text}, map[string]any{"type": "image_url", "image_url": map[string]any{"url": dataURL}}}}},
		"tools":    []artCritiqueTool{tool}, "tool_choice": map[string]any{"type": "function", "function": map[string]any{"name": request.Stage}},
	})
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	price, err := points.New(tx).QuoteArtCritique(request.ModelKey, request.Stage, len(wire)-len(dataURL), int64(len(imageBytes)), pixels, request.MaxOutputTokens)
	if errors.Is(err, points.ErrArtCritiqueRateNotConfigured) {
		return ArtCritiqueStageQuote{}, empty, fmt.Errorf("%w：%v", ErrGenerationPricing, err)
	}
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	prepared := artCritiquePrepared{wire: wire, config: config, resourceID: resourceID, contentSHA: artCritiqueDigest(imageBytes), imageBytes: int64(len(imageBytes)), imagePixels: pixels, stage: request.Stage}
	quote := ArtCritiqueStageQuote{OperationID: request.OperationID, CanvasID: request.CanvasID, CanvasRevision: request.CanvasRevision, NodeID: request.NodeID, SourceNodeID: request.SourceNodeID, ResourceID: resourceID, ContentSHA256: prepared.contentSHA, ConfigRevision: configRevision, Pricing: price}
	binding, err := json.Marshal([]any{member.TeamID, member.ID, quote.OperationID, quote.CanvasID, quote.CanvasRevision, quote.NodeID, quote.SourceNodeID, quote.ResourceID, quote.ContentSHA256, quote.ConfigRevision, quote.Pricing, artCritiqueDigest(wire)})
	if err != nil {
		return ArtCritiqueStageQuote{}, empty, err
	}
	quote.Confirmation = artCritiqueDigest(binding)
	return quote, prepared, nil
}

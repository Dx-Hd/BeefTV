package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"unicode"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

const maxGenerationBatch = 24

type GenerationBatchItem struct {
	NodeID            string `json:"nodeId"`
	Count             int    `json:"count"`
	ConfigRevision    int64  `json:"configRevision,omitempty"`
	RateRevision      int64  `json:"rateRevision,omitempty"`
	PromptFingerprint string `json:"promptFingerprint,omitempty"`
}

type GenerationBatchQuoteItem struct {
	Count int             `json:"count"`
	Quote GenerationQuote `json:"quote"`
}

type GenerationBatchQuote struct {
	CanvasID       string                     `json:"canvasId"`
	CanvasRevision int64                      `json:"canvasRevision"`
	Items          []GenerationBatchQuoteItem `json:"items"`
	TotalPoints    int64                      `json:"totalPoints"`
	TotalTasks     int                        `json:"totalTasks"`
}

type GenerationBatchRequest struct {
	OperationID    string                `json:"operationId"`
	CanvasID       string                `json:"canvasId"`
	CanvasRevision int64                 `json:"canvasRevision"`
	Items          []GenerationBatchItem `json:"items"`
}

type GenerationBatchResult struct {
	Charges  []model.TeamGenerationCharge `json:"charges"`
	Points   int64                        `json:"points"`
	Replayed bool                         `json:"replayed"`
}

func validateGenerationBatch(canvasID string, items []GenerationBatchItem) error {
	if canvasID == "" || canvasID != strings.TrimSpace(canvasID) || len(canvasID) > 80 || len(items) == 0 || len(items) > maxGenerationBatch {
		return ErrInvalid
	}
	seen, total := map[string]bool{}, 0
	for _, item := range items {
		if item.NodeID == "" || item.NodeID != strings.TrimSpace(item.NodeID) || len(item.NodeID) > 80 || seen[item.NodeID] || item.Count < 1 || item.Count > maxGenerationBatch || item.ConfigRevision < 0 || item.RateRevision < 0 {
			return ErrInvalid
		}
		seen[item.NodeID] = true
		total += item.Count
	}
	if total > maxGenerationBatch {
		return ErrInvalid
	}
	return nil
}

func (g *Generation) quoteBatch(tx *gorm.DB, member model.TeamMember, canvasID string, items []GenerationBatchItem) (GenerationBatchQuote, map[string]any, error) {
	var result GenerationBatchQuote
	if err := validateGenerationBatch(canvasID, items); err != nil {
		return result, nil, err
	}
	raw, err := g.binder.BindDomain(tx).UserCanvasProject(member.TeamID, canvasID)
	if err != nil {
		return result, nil, err
	}
	var document map[string]any
	var header struct {
		Revision int64 `json:"revision"`
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if decoder.Decode(&document) != nil || json.Unmarshal(raw, &header) != nil || header.Revision < 1 {
		return result, nil, ErrInvalid
	}
	selected := make(map[string]bool, len(items))
	for _, item := range items {
		selected[item.NodeID] = true
	}
	if edges, ok := document["connections"].([]any); ok {
		for _, value := range edges {
			edge, _ := value.(map[string]any)
			from, _ := edge["fromNodeId"].(string)
			to, _ := edge["toNodeId"].(string)
			if selected[from] && selected[to] {
				return result, nil, ErrGenerationMode
			}
		}
	}
	result = GenerationBatchQuote{CanvasID: canvasID, CanvasRevision: header.Revision, Items: make([]GenerationBatchQuoteItem, 0, len(items))}
	for _, item := range items {
		quote, _, err := g.inspect(tx, member, canvasID, item.NodeID)
		if err != nil {
			return GenerationBatchQuote{}, nil, err
		}
		if (quote.FirstFrameNodeID != "" || quote.VideoFramePlan != nil) && item.Count != 1 {
			return GenerationBatchQuote{}, nil, ErrGenerationMode
		}
		if quote.CanvasRevision != header.Revision || quote.Pricing.Points < 0 || quote.Pricing.Points > (maxPoints-result.TotalPoints)/int64(item.Count) {
			return GenerationBatchQuote{}, nil, ErrGenerationChanged
		}
		result.Items = append(result.Items, GenerationBatchQuoteItem{Count: item.Count, Quote: quote})
		result.TotalPoints += int64(item.Count) * quote.Pricing.Points
		result.TotalTasks += item.Count
	}
	return result, document, nil
}

func (g *Generation) QuoteBatch(token, canvasID string, items []GenerationBatchItem) (GenerationBatchQuote, error) {
	var result GenerationBatchQuote
	err := g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		result, _, err = g.quoteBatch(tx, member, canvasID, items)
		return err
	})
	return result, err
}

func generationBatchPosition(value any) float64 {
	switch number := value.(type) {
	case float64:
		return number
	case json.Number:
		position, _ := number.Float64()
		return position
	default:
		return 0
	}
}

func generationBatchNodes(document map[string]any, items []GenerationBatchItem) ([][]string, error) {
	nodes, ok := document["nodes"].([]any)
	if !ok {
		return nil, ErrInvalid
	}
	edges, _ := document["connections"].([]any)
	if edges == nil {
		edges = []any{}
	}
	original := make(map[string]map[string]any, len(nodes))
	for _, value := range nodes {
		node, _ := value.(map[string]any)
		if id, ok := node["id"].(string); ok {
			original[id] = node
		}
	}
	created := make([][]string, 0, len(items))
	for _, item := range items {
		source := original[item.NodeID]
		metadata, _ := source["metadata"].(map[string]any)
		if source == nil || metadata == nil {
			return nil, ErrGenerationMode
		}
		for _, key := range []string{"taskId", "taskClientOperationId", "storageKey"} {
			if value, _ := metadata[key].(string); strings.TrimSpace(value) != "" {
				return nil, ErrGenerationMode
			}
		}
		if metadata["status"] == "loading" || metadata["taskStatus"] == "queued" || metadata["taskStatus"] == "running" || metadata["generationSubmissionState"] == "submitting" {
			return nil, ErrGenerationMode
		}
		ids := []string{item.NodeID}
		for index := 1; index < item.Count; index++ {
			copy := make(map[string]any, len(source))
			for key, value := range source {
				copy[key] = value
			}
			id := kernel.NewID()
			copy["id"] = id
			title, _ := source["title"].(string)
			if title == "" {
				title = "生成结果"
			}
			copy["title"] = fmt.Sprintf("%s · %d", title, index+1)
			position, _ := source["position"].(map[string]any)
			x, y := generationBatchPosition(position["x"]), generationBatchPosition(position["y"])
			copy["position"] = map[string]any{"x": x + float64(index*300), "y": y}
			clonedMetadata := map[string]any{"status": "idle"}
			for _, key := range []string{"model", "prompt", "composerContent", "teamGenerationPromptInput", "teamGenerationCompiledPrompt", "promptTemplateOperation", "promptTemplateVariables", "size", "quality", "count", "transparentBackground", "seconds", "vquality", "generateAudio", "watermark", "audioVoice", "audioFormat", "audioSpeed", "audioPitch", "audioVolume", "audioInstructions", "imageMaskNodeId"} {
				if value, exists := metadata[key]; exists {
					clonedMetadata[key] = value
				}
			}
			copy["metadata"] = clonedMetadata
			nodes = append(nodes, copy)
			for _, value := range edges {
				edge, _ := value.(map[string]any)
				if edge["toNodeId"] != item.NodeID {
					continue
				}
				clonedEdge := make(map[string]any, len(edge))
				for key, value := range edge {
					clonedEdge[key] = value
				}
				clonedEdge["id"], clonedEdge["toNodeId"] = kernel.NewID(), id
				edges = append(edges, clonedEdge)
			}
			ids = append(ids, id)
		}
		created = append(created, ids)
	}
	document["nodes"], document["connections"] = nodes, edges
	return created, nil
}

func (g *Generation) SubmitBatch(token string, request GenerationBatchRequest) (GenerationBatchResult, error) {
	var result GenerationBatchResult
	request.OperationID = strings.TrimSpace(request.OperationID)
	if request.OperationID == "" || len(request.OperationID) > 128 || strings.IndexFunc(request.OperationID, unicode.IsControl) >= 0 || request.CanvasRevision < 1 {
		return result, ErrInvalid
	}
	if err := validateGenerationBatch(request.CanvasID, request.Items); err != nil {
		return result, err
	}
	raw, err := json.Marshal(request)
	if err != nil {
		return result, err
	}
	digest := sha256.Sum256(raw)
	requestHash := hex.EncodeToString(digest[:])
	err = g.db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", member.TeamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		var receipt model.TeamGenerationBatch
		err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, request.OperationID).First(&receipt).Error
		if err == nil {
			if receipt.MemberID != member.ID || receipt.RequestHash != requestHash {
				return ErrPointOperationConflict
			}
			var ids []string
			if json.Unmarshal([]byte(receipt.ChargeIDs), &ids) != nil || len(ids) == 0 || len(ids) > maxGenerationBatch {
				return ErrGenerationReview
			}
			result.Points, result.Replayed = receipt.Points, true
			for _, id := range ids {
				var charge model.TeamGenerationCharge
				if err := tx.Where("id = ? AND team_id = ? AND member_id = ?", id, member.TeamID, member.ID).First(&charge).Error; err != nil {
					return err
				}
				result.Charges = append(result.Charges, charge)
			}
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		quote, document, err := g.quoteBatch(tx, member, request.CanvasID, request.Items)
		if err != nil {
			return err
		}
		if quote.CanvasRevision != request.CanvasRevision {
			return ErrGenerationChanged
		}
		for index, item := range request.Items {
			if item.ConfigRevision != quote.Items[index].Quote.ConfigRevision || item.RateRevision != quote.Items[index].Quote.Pricing.RateRevision || item.PromptFingerprint != quote.Items[index].Quote.PromptFingerprint {
				return ErrGenerationChanged
			}
		}
		if err := checkMemberPointLimit(tx, member.TeamID, member.ID, quote.TotalPoints); err != nil {
			return err
		}
		var account model.TeamPointAccount
		if err := tx.First(&account, "team_id = ?", member.TeamID).Error; err != nil {
			return err
		}
		if account.Balance < quote.TotalPoints {
			return ErrGenerationFunds
		}
		ids, err := generationBatchNodes(document, request.Items)
		if err != nil {
			return err
		}
		revision := quote.CanvasRevision
		if quote.TotalTasks > len(request.Items) {
			encoded, err := json.Marshal(map[string]any{"nodes": document["nodes"], "connections": document["connections"]})
			if err != nil {
				return err
			}
			summary, _, err := g.binder.BindDomain(tx).CommitUserCanvasDocument(member.TeamID, request.CanvasID, revision, encoded)
			if err != nil {
				return err
			}
			revision = summary.Revision
		}
		bound := NewGeneration(tx, g.binder, g.tasks)
		bound.characterMediaEnabled = g.characterMediaEnabled
		chargeIDs := make([]string, 0, quote.TotalTasks)
		for itemIndex, nodeIDs := range ids {
			for _, nodeID := range nodeIDs {
				current, _, err := bound.inspect(tx, member, request.CanvasID, nodeID)
				if err != nil {
					return err
				}
				expected := quote.Items[itemIndex].Quote
				if current.CanvasRevision != revision || current.ConfigRevision != expected.ConfigRevision || current.Pricing != expected.Pricing || current.MaskNodeID != expected.MaskNodeID || current.PromptFingerprint != expected.PromptFingerprint {
					return ErrGenerationChanged
				}
				childID := fmt.Sprintf("batch:%x", sha256.Sum256([]byte(member.TeamID+"\x00"+request.OperationID+"\x00"+fmt.Sprint(len(chargeIDs)))))
				charge, replayed, err := bound.Submit(token, GenerationRequest{OperationID: childID, CanvasID: request.CanvasID, NodeID: nodeID, CanvasRevision: revision, ConfigRevision: current.ConfigRevision, RateRevision: current.Pricing.RateRevision, PromptFingerprint: current.PromptFingerprint})
				if err != nil {
					return err
				}
				if replayed {
					return ErrPointOperationConflict
				}
				result.Charges = append(result.Charges, charge)
				chargeIDs = append(chargeIDs, charge.ID)
				var canvas model.CanvasProject
				if err := tx.Select("revision").Where("id = ? AND user_id = ?", request.CanvasID, member.TeamID).First(&canvas).Error; err != nil {
					return err
				}
				revision = canvas.Revision
			}
		}
		encodedIDs, err := json.Marshal(chargeIDs)
		if err != nil {
			return err
		}
		receipt = model.TeamGenerationBatch{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: request.OperationID, RequestHash: requestHash, CanvasID: request.CanvasID, Points: quote.TotalPoints, ChargeIDs: string(encodedIDs)}
		if err := tx.Create(&receipt).Error; err != nil {
			return err
		}
		result.Points = quote.TotalPoints
		return nil
	})
	if err != nil {
		return GenerationBatchResult{}, err
	}
	return result, nil
}

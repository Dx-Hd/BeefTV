package team

import (
	"context"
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

type UpscaleBatchItem struct {
	ProcessorNodeID string `json:"processorNodeId"`
	SourceNodeID    string `json:"sourceNodeId"`
	OutputNodeID    string `json:"outputNodeId"`
}

type UpscaleBatchQuoteRequest struct {
	CanvasID string             `json:"canvasId"`
	Items    []UpscaleBatchItem `json:"items"`
}

type UpscaleBatchQuote struct {
	CanvasID       string         `json:"canvasId"`
	CanvasRevision int64          `json:"canvasRevision"`
	Items          []UpscaleQuote `json:"items"`
	TotalPoints    int64          `json:"totalPoints"`
}

type UpscaleBatchRequestItem struct {
	UpscaleBatchItem
	RateRevision int64  `json:"rateRevision"`
	QuoteHash    string `json:"quoteHash"`
}

type UpscaleBatchRequest struct {
	OperationID    string                    `json:"operationId"`
	CanvasID       string                    `json:"canvasId"`
	CanvasRevision int64                     `json:"canvasRevision"`
	Items          []UpscaleBatchRequestItem `json:"items"`
}

type UpscaleBatchResult struct {
	Charges  []model.TeamGenerationCharge `json:"charges"`
	Points   int64                        `json:"points"`
	Replayed bool                         `json:"replayed"`
}

func validateUpscaleBatch(canvasID string, items []UpscaleBatchItem) error {
	if canvasID == "" || canvasID != strings.TrimSpace(canvasID) || len(canvasID) > 80 || strings.IndexFunc(canvasID, unicode.IsControl) >= 0 || len(items) == 0 || len(items) > maxGenerationBatch {
		return ErrInvalid
	}
	sources, outputs := map[string]bool{}, map[string]bool{}
	processor := items[0].ProcessorNodeID
	for _, item := range items {
		for _, id := range []string{item.ProcessorNodeID, item.SourceNodeID, item.OutputNodeID} {
			if id == "" || id != strings.TrimSpace(id) || len(id) > 80 || strings.IndexFunc(id, unicode.IsControl) >= 0 {
				return ErrInvalid
			}
		}
		if item.ProcessorNodeID != processor || item.SourceNodeID == processor || item.OutputNodeID == processor || sources[item.SourceNodeID] || outputs[item.OutputNodeID] {
			return ErrInvalid
		}
		sources[item.SourceNodeID], outputs[item.OutputNodeID] = true, true
	}
	for source := range sources {
		if outputs[source] {
			return ErrInvalid
		}
	}
	return nil
}

func (g *Generation) inspectUpscaleBatch(ctx context.Context, tx *gorm.DB, member model.TeamMember, request UpscaleBatchQuoteRequest, verified []upscaleInspection) (UpscaleBatchQuote, []upscaleInspection, error) {
	var quote UpscaleBatchQuote
	if err := validateUpscaleBatch(request.CanvasID, request.Items); err != nil {
		return quote, nil, err
	}
	if verified != nil && len(verified) != len(request.Items) {
		return quote, nil, ErrGenerationChanged
	}
	quote = UpscaleBatchQuote{CanvasID: request.CanvasID, Items: make([]UpscaleQuote, 0, len(request.Items))}
	inspections := make([]upscaleInspection, 0, len(request.Items))
	for index, item := range request.Items {
		target := UpscaleTarget{CanvasID: request.CanvasID, ProcessorNodeID: item.ProcessorNodeID, SourceNodeID: item.SourceNodeID, OutputNodeID: item.OutputNodeID}
		var source *upscaleInspection
		if verified != nil {
			source = &verified[index]
		}
		inspection, err := g.inspectUpscale(ctx, tx, member, target, source)
		if err != nil {
			return UpscaleBatchQuote{}, nil, err
		}
		if quote.CanvasRevision == 0 {
			quote.CanvasRevision = inspection.quote.CanvasRevision
		}
		if inspection.quote.CanvasRevision != quote.CanvasRevision || inspection.quote.Pricing.Points < 0 || inspection.quote.Pricing.Points > maxPoints-quote.TotalPoints {
			return UpscaleBatchQuote{}, nil, ErrGenerationChanged
		}
		quote.TotalPoints += inspection.quote.Pricing.Points
		quote.Items = append(quote.Items, inspection.quote)
		inspections = append(inspections, inspection)
	}
	return quote, inspections, nil
}

func (g *Generation) QuoteUpscaleBatch(ctx context.Context, token string, request UpscaleBatchQuoteRequest) (UpscaleBatchQuote, error) {
	var quote UpscaleBatchQuote
	db := g.db.WithContext(ctx)
	member, err := generationMember(db, token)
	if err != nil {
		return quote, err
	}
	_, verified, err := g.inspectUpscaleBatch(ctx, db, member, request, nil)
	if err != nil {
		return quote, err
	}
	err = db.Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		quote, _, err = g.inspectUpscaleBatch(ctx, tx, member, request, verified)
		return err
	})
	return quote, err
}

func upscaleBatchKey(teamID, operationID string) string {
	digest := sha256.Sum256([]byte("team-upscale-batch-v1\x00" + teamID + "\x00" + operationID))
	return "upscale-batch:" + hex.EncodeToString(digest[:])
}

func validUpscaleBatchOperation(value string) bool {
	return value != "" && value == strings.TrimSpace(value) && len(value) <= 128 && strings.IndexFunc(value, unicode.IsControl) < 0
}

func upscaleBatchChildOperation(key string, index int) string {
	digest := sha256.Sum256([]byte(key + "\x00" + fmt.Sprint(index)))
	return "upscale-item:" + hex.EncodeToString(digest[:])
}

func readUpscaleBatch(tx *gorm.DB, receipt model.TeamGenerationBatch) (UpscaleBatchResult, error) {
	var result UpscaleBatchResult
	var ids []string
	if json.Unmarshal([]byte(receipt.ChargeIDs), &ids) != nil || len(ids) == 0 || len(ids) > maxGenerationBatch || receipt.Points < 0 {
		return result, ErrGenerationReview
	}
	seenIDs, seenNodes, seenTasks := map[string]bool{}, map[string]bool{}, map[string]bool{}
	result = UpscaleBatchResult{Charges: make([]model.TeamGenerationCharge, 0, len(ids)), Points: receipt.Points, Replayed: true}
	var total int64
	for index, id := range ids {
		if id == "" || seenIDs[id] {
			return UpscaleBatchResult{}, ErrGenerationReview
		}
		seenIDs[id] = true
		var charge model.TeamGenerationCharge
		if err := tx.Where("id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND kind = ?", id, receipt.TeamID, receipt.MemberID, receipt.CanvasID, "upscale").First(&charge).Error; err != nil {
			return UpscaleBatchResult{}, ErrGenerationReview
		}
		if charge.OperationID != upscaleBatchChildOperation(receipt.OperationID, index) || charge.NodeID == "" || charge.TaskID == "" || seenNodes[charge.NodeID] || seenTasks[charge.TaskID] || charge.Points < 0 || charge.Points > maxPoints-total {
			return UpscaleBatchResult{}, ErrGenerationReview
		}
		seenNodes[charge.NodeID], seenTasks[charge.TaskID] = true, true
		var binding model.TeamUpscaleSubmission
		if err := tx.Where("task_id = ? AND charge_id = ? AND team_id = ? AND member_id = ? AND canvas_id = ? AND output_node_id = ?", charge.TaskID, charge.ID, receipt.TeamID, receipt.MemberID, receipt.CanvasID, charge.NodeID).First(&binding).Error; err != nil {
			return UpscaleBatchResult{}, ErrGenerationReview
		}
		total += charge.Points
		result.Charges = append(result.Charges, charge)
	}
	if total != receipt.Points {
		return UpscaleBatchResult{}, ErrGenerationReview
	}
	return result, nil
}

func (g *Generation) UpscaleBatchByOperation(ctx context.Context, token, operationID string) (UpscaleBatchResult, error) {
	var result UpscaleBatchResult
	if !validUpscaleBatchOperation(operationID) {
		return result, ErrInvalid
	}
	err := g.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
		member, err := generationMember(tx, token)
		if err != nil {
			return err
		}
		var receipt model.TeamGenerationBatch
		if err := tx.Where("team_id = ? AND operation_id = ?", member.TeamID, upscaleBatchKey(member.TeamID, operationID)).First(&receipt).Error; err != nil {
			return err
		}
		if receipt.MemberID != member.ID {
			return ErrForbidden
		}
		result, err = readUpscaleBatch(tx, receipt)
		return err
	})
	return result, err
}

func (g *Generation) SubmitUpscaleBatch(ctx context.Context, token string, request UpscaleBatchRequest) (UpscaleBatchResult, error) {
	var result UpscaleBatchResult
	if !validUpscaleBatchOperation(request.OperationID) || request.CanvasRevision < 1 {
		return result, ErrInvalid
	}
	items := make([]UpscaleBatchItem, len(request.Items))
	for index, item := range request.Items {
		items[index] = item.UpscaleBatchItem
		if item.RateRevision < 1 || len(item.QuoteHash) != sha256.Size*2 {
			return result, ErrInvalid
		}
	}
	if err := validateUpscaleBatch(request.CanvasID, items); err != nil {
		return result, err
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return result, err
	}
	digest := sha256.Sum256(append([]byte("team-upscale-batch-v1\x00"), encoded...))
	requestHash := hex.EncodeToString(digest[:])
	lookupReplay := func() (bool, error) {
		found := false
		err := g.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
			member, err := generationMember(tx, token)
			if err != nil {
				return err
			}
			var receipt model.TeamGenerationBatch
			err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, upscaleBatchKey(member.TeamID, request.OperationID)).First(&receipt).Error
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return nil
			}
			if err != nil {
				return err
			}
			if receipt.MemberID != member.ID || receipt.CanvasID != request.CanvasID || receipt.RequestHash != requestHash {
				return ErrPointOperationConflict
			}
			result, err = readUpscaleBatch(tx, receipt)
			found = err == nil
			return err
		})
		return found, err
	}
	if found, err := lookupReplay(); err != nil || found {
		return result, err
	}
	db := g.db.WithContext(ctx)
	member, err := generationMember(db, token)
	var verified []upscaleInspection
	if err == nil {
		_, verified, err = g.inspectUpscaleBatch(ctx, db, member, UpscaleBatchQuoteRequest{CanvasID: request.CanvasID, Items: items}, nil)
	}
	if err != nil {
		if found, lookupErr := lookupReplay(); lookupErr != nil || found {
			return result, lookupErr
		}
		return result, err
	}
	err = g.db.WithContext(ctx).Transaction(func(tx *gorm.DB) error {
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
		key := upscaleBatchKey(member.TeamID, request.OperationID)
		var receipt model.TeamGenerationBatch
		err = tx.Where("team_id = ? AND operation_id = ?", member.TeamID, key).First(&receipt).Error
		if err == nil {
			if receipt.MemberID != member.ID || receipt.CanvasID != request.CanvasID || receipt.RequestHash != requestHash {
				return ErrPointOperationConflict
			}
			result, err = readUpscaleBatch(tx, receipt)
			return err
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		quote, inspections, err := g.inspectUpscaleBatch(ctx, tx, member, UpscaleBatchQuoteRequest{CanvasID: request.CanvasID, Items: items}, verified)
		if err != nil {
			return err
		}
		if quote.CanvasRevision != request.CanvasRevision {
			return ErrGenerationChanged
		}
		for index, item := range request.Items {
			if quote.Items[index].QuoteHash != item.QuoteHash || quote.Items[index].Pricing.RateRevision != item.RateRevision {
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
		result.Charges = make([]model.TeamGenerationCharge, 0, len(items))
		chargeIDs := make([]string, 0, len(items))
		for index, item := range items {
			target := UpscaleTarget{CanvasID: request.CanvasID, ProcessorNodeID: item.ProcessorNodeID, SourceNodeID: item.SourceNodeID, OutputNodeID: item.OutputNodeID}
			current, err := g.inspectUpscale(ctx, tx, member, target, &inspections[index])
			if err != nil {
				return err
			}
			if current.facts != inspections[index].facts || current.quote.Pricing != inspections[index].quote.Pricing || current.quote.ModelKey != inspections[index].quote.ModelKey {
				return ErrGenerationChanged
			}
			child := UpscaleRequest{UpscaleTarget: target, OperationID: upscaleBatchChildOperation(key, index), CanvasRevision: current.quote.CanvasRevision, RateRevision: current.quote.Pricing.RateRevision, QuoteHash: current.quote.QuoteHash}
			childBytes, err := json.Marshal(child)
			if err != nil {
				return err
			}
			childDigest := sha256.Sum256(childBytes)
			var charge model.TeamGenerationCharge
			var replayed bool
			if err := g.reserveUpscaleTx(ctx, tx, member, child, hex.EncodeToString(childDigest[:]), &inspections[index], &charge, &replayed); err != nil {
				return err
			}
			if replayed {
				return ErrPointOperationConflict
			}
			result.Charges = append(result.Charges, charge)
			chargeIDs = append(chargeIDs, charge.ID)
		}
		encodedIDs, err := json.Marshal(chargeIDs)
		if err != nil {
			return err
		}
		receipt = model.TeamGenerationBatch{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: key, RequestHash: requestHash, CanvasID: request.CanvasID, Points: quote.TotalPoints, ChargeIDs: string(encodedIDs)}
		if err := tx.Create(&receipt).Error; err != nil {
			return err
		}
		result.Points = quote.TotalPoints
		return nil
	})
	if err != nil {
		return UpscaleBatchResult{}, err
	}
	return result, nil
}

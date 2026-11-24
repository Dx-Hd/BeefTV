package team

import (
	"errors"
	"strings"
	"unicode"
	"unicode/utf8"

	"gorm.io/gorm"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
)

var ErrPointBalanceChanged = errors.New("团队余额已变化，请核对最新余额后重新确认")
var ErrPointGrantChanged = errors.New("原单已被更正，请刷新流水后重新确认")
var ErrPointCorrectionFunds = errors.New("团队可用余额不足，无法扣回这笔积分")

func changePointBalance(tx *gorm.DB, teamID string, delta int64, expected *int64) error {
	var account model.TeamPointAccount
	if err := tx.First(&account, "team_id = ?", teamID).Error; err != nil {
		return err
	}
	if expected != nil && account.Balance != *expected {
		return ErrPointBalanceChanged
	}
	if delta < 0 && account.Balance < -delta {
		return ErrPointCorrectionFunds
	}
	if delta > 0 {
		var reserved int64
		if err := tx.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND status = ?", teamID, "reserved").Select("COALESCE(SUM(points),0)").Scan(&reserved).Error; err != nil {
			return err
		}
		if reserved < 0 || reserved > maxPoints-delta || account.Balance > maxPoints-delta-reserved {
			return ErrPointLimit
		}
	}
	changed := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance = ?", teamID, account.Balance).Update("balance", gorm.Expr("balance + ?", delta))
	if changed.Error != nil {
		return changed.Error
	}
	if changed.RowsAffected != 1 {
		return ErrPointBalanceChanged
	}
	return nil
}

type PointCorrection struct {
	OperationID    string `json:"operationId"`
	ExpectedTotal  *int64 `json:"expectedTotal"`
	CorrectedTotal *int64 `json:"correctedTotal"`
	Reason         string `json:"reason"`
}

func (s *Service) CorrectPointGrant(teamID, sourceID string, p Principal, req PointCorrection) (model.TeamPointEvent, error) {
	var receipt model.TeamPointEvent
	req.OperationID, req.Reason = strings.TrimSpace(req.OperationID), strings.TrimSpace(req.Reason)
	if p.pointAccountID == "" {
		return receipt, ErrForbidden
	}
	if req.OperationID == "" || len(req.OperationID) > 128 || req.Reason == "" || utf8.RuneCountInString(req.Reason) > 200 || strings.IndexFunc(req.OperationID+req.Reason, unicode.IsControl) >= 0 || req.ExpectedTotal == nil || req.CorrectedTotal == nil {
		return receipt, ErrInvalid
	}
	expect, target := *req.ExpectedTotal, *req.CorrectedTotal
	if expect < 0 || expect > maxPoints || target < 0 || target > maxPoints || target == expect {
		return receipt, ErrInvalid
	}
	delta := target - expect
	err := s.db.Transaction(func(tx *gorm.DB) error {
		actor, err := p.pointAdministrator(tx)
		if err != nil {
			return err
		}
		if _, err := authorize(tx, teamID, p, RoleAdmin); err != nil {
			return err
		}
		if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", teamID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
			return err
		}
		var source model.TeamPointEvent
		if err := tx.First(&source, "id = ? AND team_id = ? AND kind = ?", sourceID, teamID, "grant").Error; err != nil {
			return err
		}
		err = tx.Where("team_id = ? AND operation_id = ?", teamID, req.OperationID).First(&receipt).Error
		if err == nil {
			if receipt.Kind != "grant_correction" || receipt.SourceEventID != source.ID || receipt.ActorID != actor || receipt.Amount != delta || receipt.CorrectedTotal == nil || *receipt.CorrectedTotal != target || receipt.Note != req.Reason {
				return ErrPointOperationConflict
			}
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		var adjustment int64
		if err := tx.Model(&model.TeamPointEvent{}).Where("team_id = ? AND source_event_id = ? AND kind = ?", teamID, source.ID, "grant_correction").Select("COALESCE(SUM(amount),0)").Scan(&adjustment).Error; err != nil {
			return err
		}
		if source.Amount+adjustment != expect {
			return ErrPointGrantChanged
		}
		if err := reconcileTeamCharges(tx, teamID); err != nil {
			return err
		}
		if err := changePointBalance(tx, teamID, delta, nil); err != nil {
			return err
		}
		receipt = model.TeamPointEvent{ID: kernel.NewID(), TeamID: teamID, OperationID: req.OperationID, ActorID: actor, Kind: "grant_correction", Amount: delta, Note: req.Reason, SourceEventID: source.ID, CorrectedTotal: &target}
		return tx.Create(&receipt).Error
	})
	return receipt, err
}

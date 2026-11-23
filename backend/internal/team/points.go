package team

import (
	"errors"
	"fmt"
	"net/http"
	"strings"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

var ErrPointOperationConflict = errors.New("积分操作编号已用于其他操作")
var ErrPointLimit = errors.New("团队积分超出可用范围")

const maxPoints int64 = 9007199254740991

type PointAccountView struct {
	Account model.TeamPointAccount `json:"account"`
	Events  []model.TeamPointEvent `json:"events"`
}

type MemberPointUsage struct {
	MemberID       string `json:"memberId"`
	Limit          *int64 `json:"limit"`
	LimitRevision  int64  `json:"limitRevision"`
	Settled        int64  `json:"settled"`
	Reserved       int64  `json:"reserved"`
	Refunded       int64  `json:"refunded"`
	SettledCapped  bool   `json:"settledCapped"`
	ReservedCapped bool   `json:"reservedCapped"`
	RefundedCapped bool   `json:"refundedCapped"`
}

func (s *Service) MemberPointUsage(teamID string, principal Principal) ([]MemberPointUsage, error) {
	result := make([]MemberPointUsage, 0)
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		members := tx.Model(&model.TeamMember{}).Where("team_id = ?", teamID)
		onlySelf := false
		if principal.MemberID != "" {
			var actor model.TeamMember
			if err := tx.First(&actor, "team_id = ? AND id = ?", teamID, principal.MemberID).Error; err != nil {
				return err
			}
			if actor.Role != RoleAdmin {
				onlySelf = true
				members = members.Where("id = ?", actor.ID)
			}
		}
		var memberIDs []string
		if err := members.Order("created_at, id").Pluck("id", &memberIDs).Error; err != nil {
			return err
		}
		positions := make(map[string]int, len(memberIDs))
		for _, id := range memberIDs {
			positions[id] = len(result)
			result = append(result, MemberPointUsage{MemberID: id})
		}
		if len(memberIDs) == 0 {
			return nil
		}
		limits := tx.Where("team_id = ?", teamID)
		if onlySelf {
			limits = limits.Where("member_id = ?", principal.MemberID)
		}
		var rowsOfLimits []model.TeamMemberPointLimit
		if err := limits.Find(&rowsOfLimits).Error; err != nil {
			return err
		}
		for _, limit := range rowsOfLimits {
			if position, exists := positions[limit.MemberID]; exists {
				result[position].Limit = limit.Limit
				result[position].LimitRevision = limit.Revision
			}
		}
		charges := tx.Model(&model.TeamGenerationCharge{}).Select("member_id", "status", "points").Where("team_id = ?", teamID)
		if onlySelf {
			charges = charges.Where("member_id = ?", principal.MemberID)
		}
		rows, err := charges.Rows()
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var memberID, status string
			var points int64
			if err := rows.Scan(&memberID, &status, &points); err != nil {
				return err
			}
			if points < 0 || points > maxPoints {
				return ErrPointLimit
			}
			position, exists := positions[memberID]
			if !exists {
				continue
			}
			usage := &result[position]
			var total *int64
			var capped *bool
			switch status {
			case "settled":
				total, capped = &usage.Settled, &usage.SettledCapped
			case "reserved":
				total, capped = &usage.Reserved, &usage.ReservedCapped
			case "refunded":
				total, capped = &usage.Refunded, &usage.RefundedCapped
			default:
				return errors.New("团队生成积分状态无效")
			}
			if points > maxPoints-*total {
				*total, *capped = maxPoints, true
			} else {
				*total += points
			}
		}
		return rows.Err()
	})
	return result, err
}

func (s *Service) SetMemberPointLimit(teamID, memberID string, principal Principal, limit *int64, revision int64) error {
	if principal.WorkspaceID == "" || principal.MemberID != "" {
		return ErrForbidden
	}
	if revision < 0 || revision >= maxPoints || (limit != nil && (*limit < 0 || *limit > maxPoints)) {
		return ErrInvalid
	}
	return s.db.Transaction(func(tx *gorm.DB) error {
		actorID, authErr := principal.pointAdministrator(tx)
		if authErr != nil {
			return authErr
		}
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		locked := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", teamID).UpdateColumn("team_id", gorm.Expr("team_id"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return ErrForbidden
		}
		var member model.TeamMember
		if err := tx.First(&member, "id = ? AND team_id = ?", memberID, teamID).Error; err != nil {
			return err
		}
		var current model.TeamMemberPointLimit
		err := tx.First(&current, "member_id = ? AND team_id = ?", memberID, teamID).Error
		if errors.Is(err, gorm.ErrRecordNotFound) {
			if revision != 0 {
				return kernel.NewAppError(http.StatusConflict, "成员积分上限已变化，请刷新后重试")
			}
			if limit == nil {
				return nil
			}
			current = model.TeamMemberPointLimit{MemberID: memberID, TeamID: teamID, Limit: limit, Revision: 1}
			if err := tx.Create(&current).Error; err != nil {
				return err
			}
		} else if err != nil {
			return err
		} else {
			if current.Revision != revision {
				return kernel.NewAppError(http.StatusConflict, "成员积分上限已变化，请刷新后重试")
			}
			if (current.Limit == nil && limit == nil) || (current.Limit != nil && limit != nil && *current.Limit == *limit) {
				return nil
			}
			updated := tx.Model(&model.TeamMemberPointLimit{}).Where("member_id = ? AND team_id = ? AND revision = ?", memberID, teamID, revision).
				Updates(map[string]any{"point_limit": limit, "revision": revision + 1})
			if updated.Error != nil {
				return updated.Error
			}
			if updated.RowsAffected != 1 {
				return kernel.NewAppError(http.StatusConflict, "成员积分上限已变化，请刷新后重试")
			}
		}
		note := fmt.Sprintf("成员 %s 的累计生成积分上限已取消", memberID)
		if limit != nil {
			note = fmt.Sprintf("成员 %s 的累计生成积分上限设为 %d", memberID, *limit)
		}
		return tx.Create(&model.TeamPointEvent{ID: kernel.NewID(), TeamID: teamID, OperationID: "member-limit:" + kernel.NewID(), ActorID: actorID, Kind: "limit", Note: note}).Error
	})
}

func checkMemberPointLimit(tx *gorm.DB, teamID, memberID string, points int64) error {
	var limit model.TeamMemberPointLimit
	err := tx.First(&limit, "team_id = ? AND member_id = ?", teamID, memberID).Error
	if errors.Is(err, gorm.ErrRecordNotFound) || (err == nil && limit.Limit == nil) {
		return nil
	}
	if err != nil {
		return err
	}
	if *limit.Limit < 0 || *limit.Limit > maxPoints || points < 0 || points > *limit.Limit {
		return ErrGenerationQuota
	}
	remaining := *limit.Limit - points
	rows, err := tx.Model(&model.TeamGenerationCharge{}).Select("points").Where("team_id = ? AND member_id = ? AND status IN ?", teamID, memberID, []string{"settled", "reserved"}).Rows()
	if err != nil {
		return err
	}
	defer rows.Close()
	for rows.Next() {
		var charged int64
		if err := rows.Scan(&charged); err != nil {
			return err
		}
		if charged < 0 || charged > remaining {
			return ErrGenerationQuota
		}
		remaining -= charged
	}
	return rows.Err()
}

type GenerationCostView struct {
	Charge                   model.TeamGenerationCharge `json:"charge"`
	APICostMicros            *int64                     `json:"apiCostMicros"`
	APICostMicrosPerSec      *int64                     `json:"apiCostMicrosPerSecond"`
	APICostMicrosPerThousand *int64                     `json:"apiCostMicrosPerThousand"`
	ImageReference           bool                       `json:"imageReference"`
	ReferenceImages          int                        `json:"referenceImages"`
	TaskStatus               model.TaskStatus           `json:"taskStatus"`
	Reviewable               bool                       `json:"reviewable"`
}

func (s *Service) GenerationCosts(teamID string, principal Principal, offset int) ([]GenerationCostView, error) {
	if principal.WorkspaceID == "" || principal.MemberID != "" {
		return nil, ErrForbidden
	}
	if offset < 0 || offset > 10000000 {
		return nil, ErrInvalid
	}
	if _, err := authorize(s.db, teamID, principal, RoleAdmin); err != nil {
		return nil, err
	}
	var charges []model.TeamGenerationCharge
	if err := s.db.Where("team_id = ?", teamID).Order("CASE WHEN status = 'reserved' THEN 0 ELSE 1 END").Order("CASE WHEN status = 'reserved' THEN created_at END ASC").Order("created_at DESC, id DESC").Offset(offset).Limit(100).Find(&charges).Error; err != nil {
		return nil, err
	}
	ids := make([]string, 0, len(charges))
	for _, charge := range charges {
		ids = append(ids, charge.TaskID)
	}
	var tasks []model.Task
	if len(ids) > 0 {
		if err := s.db.Select("id", "status", "route_run", "beef_usage_state", "beef_billing_state").Where("user_id = ? AND id IN ?", teamID, ids).Find(&tasks).Error; err != nil {
			return nil, err
		}
	}
	byID := make(map[string]model.Task, len(tasks))
	for _, task := range tasks {
		byID[task.ID] = task
	}
	result := make([]GenerationCostView, 0, len(charges))
	for _, charge := range charges {
		task := byID[charge.TaskID]
		reviewable := !ArtCritiqueGenericResolutionBlocked(charge) && charge.Status == "reserved" && task.RouteRun == charge.RouteRun && (task.Status == model.TaskStatusFailed || task.Status == model.TaskStatusCancelled) && !task.MediaSettlementPending()
		view := GenerationCostView{Charge: charge, ImageReference: charge.Kind == "image" && charge.ImageReferenceSnapshot != "", ReferenceImages: model.TeamImageReferenceCount(charge.ImageReferenceSnapshot), TaskStatus: task.Status, Reviewable: reviewable}
		switch charge.Kind {
		case "art-critique":
			view.APICostMicros = &charge.APICostMicros
		case "image", "video", "audio", "upscale":
			view.APICostMicros = &charge.APICostMicros
			view.APICostMicrosPerSec = &charge.APICostMicrosPerSec
			view.APICostMicrosPerThousand = &charge.APICostMicrosPerThousand
		}
		result = append(result, view)
	}
	return result, nil
}

func (s *Service) PointAccount(teamID string, principal Principal) (PointAccountView, error) {
	result := PointAccountView{Events: make([]model.TeamPointEvent, 0)}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := authorize(tx, teamID, principal, RoleAdmin, RoleEditor, RoleViewer); err != nil {
			return err
		}
		if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", teamID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
			return err
		}
		if err := reconcileTeamCharges(tx, teamID); err != nil {
			return err
		}
		if err := tx.First(&result.Account, "team_id = ?", teamID).Error; err != nil {
			return err
		}
		return tx.Where("team_id = ?", teamID).Order("created_at DESC, id DESC").Limit(100).Find(&result.Events).Error
	})
	if err != nil {
		return PointAccountView{}, err
	}
	if principal.MemberID != "" {
		for i := range result.Events {
			result.Events[i].Note = ""
			result.Events[i].ActorID = ""
			result.Events[i].OperationID = ""
		}
	}
	return result, nil
}

func (s *Service) GrantPoints(teamID string, principal Principal, operationID string, amount int64, note string) (model.TeamPointEvent, model.TeamPointAccount, error) {
	if principal.WorkspaceID == "" || principal.MemberID != "" {
		return model.TeamPointEvent{}, model.TeamPointAccount{}, ErrForbidden
	}
	operationID, note = strings.TrimSpace(operationID), strings.TrimSpace(note)
	if operationID == "" || len(operationID) > 128 || strings.IndexFunc(operationID, unicode.IsControl) >= 0 || utf8.RuneCountInString(note) > 200 || strings.IndexFunc(note, unicode.IsControl) >= 0 || amount <= 0 || amount > maxPoints {
		return model.TeamPointEvent{}, model.TeamPointAccount{}, ErrInvalid
	}
	var event model.TeamPointEvent
	var account model.TeamPointAccount
	err := s.db.Transaction(func(tx *gorm.DB) error {
		actorID, authErr := principal.pointAdministrator(tx)
		if authErr != nil {
			return authErr
		}
		if _, err := authorize(tx, teamID, principal, RoleAdmin); err != nil {
			return err
		}
		if err := tx.Model(&model.TeamPointAccount{}).Where("team_id = ?", teamID).UpdateColumn("team_id", gorm.Expr("team_id")).Error; err != nil {
			return err
		}
		if err := reconcileTeamCharges(tx, teamID); err != nil {
			return err
		}
		err := tx.Where("team_id = ? AND operation_id = ?", teamID, operationID).First(&event).Error
		if err == nil {
			if event.ActorID != actorID || event.Kind != "grant" || event.Amount != amount || event.Note != note {
				return ErrPointOperationConflict
			}
			return tx.First(&account, "team_id = ?", teamID).Error
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		var reserved int64
		if err := tx.Model(&model.TeamGenerationCharge{}).Where("team_id = ? AND status = ?", teamID, "reserved").Select("COALESCE(SUM(points), 0)").Scan(&reserved).Error; err != nil {
			return err
		}
		if reserved < 0 || reserved > maxPoints-amount {
			return ErrPointLimit
		}
		updated := tx.Model(&model.TeamPointAccount{}).Where("team_id = ? AND balance >= 0 AND balance <= ?", teamID, maxPoints-amount-reserved).Update("balance", gorm.Expr("balance + ?", amount))
		if updated.Error != nil {
			return updated.Error
		}
		if updated.RowsAffected != 1 {
			return ErrPointLimit
		}
		event = model.TeamPointEvent{ID: kernel.NewID(), TeamID: teamID, OperationID: operationID, ActorID: actorID, Kind: "grant", Amount: amount, Note: note}
		if err := tx.Create(&event).Error; err != nil {
			return err
		}
		return tx.First(&account, "team_id = ?", teamID).Error
	})
	if err != nil {
		return model.TeamPointEvent{}, model.TeamPointAccount{}, err
	}
	return event, account, nil
}

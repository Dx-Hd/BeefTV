package team

import (
	"strings"
	"time"

	"gorm.io/gorm"
)

type LedgerFilter struct {
	From, Until             time.Time
	Kind, MemberID, EventID string
	Page, Size              int
	Snapshot                int64
}
type LedgerEntry struct {
	ID              string    `json:"id"`
	Kind            string    `json:"kind"`
	Amount          int64     `json:"amount"`
	Note            string    `json:"note"`
	CreatedAt       time.Time `json:"createdAt"`
	ActorName       string    `json:"actorName"`
	MemberID        string    `json:"memberId,omitempty"`
	MemberName      string    `json:"memberName,omitempty"`
	SourceEventID   string    `json:"sourceEventId,omitempty"`
	EffectiveTotal  *int64    `json:"effectiveTotal,omitempty"`
	CorrectedTotal  *int64    `json:"correctedTotal,omitempty"`
	TaskID          string    `json:"taskId,omitempty"`
	TaskStatus      string    `json:"taskStatus,omitempty"`
	CanvasID        string    `json:"canvasId,omitempty"`
	CanvasTitle     string    `json:"canvasTitle,omitempty"`
	CanvasAvailable bool      `json:"canvasAvailable"`
	NodeID          string    `json:"nodeId,omitempty"`
	ModelKey        string    `json:"modelKey,omitempty"`
	ChargeStatus    string    `json:"chargeStatus,omitempty"`
	ChargePoints    int64     `json:"chargePoints"`
}
type LedgerPage struct {
	Items    []LedgerEntry `json:"items"`
	Total    int64         `json:"total"`
	Snapshot int64         `json:"snapshot"`
}

func (s *Service) PointLedger(teamID string, p Principal, filter LedgerFilter) (LedgerPage, error) {
	result := LedgerPage{Items: []LedgerEntry{}}
	if p.pointAccountID == "" {
		return result, ErrForbidden
	}
	if filter.Page < 1 || filter.Page > 100000000 || filter.Size < 1 || filter.Size > 100 || filter.Snapshot < 0 || len(filter.MemberID) > 36 || len(filter.EventID) > 36 || (!filter.From.IsZero() && !filter.Until.IsZero() && !filter.From.Before(filter.Until)) {
		return result, ErrInvalid
	}
	switch filter.Kind {
	case "", "grant", "grant_correction", "limit", "reserve", "settled", "refunded":
	default:
		return result, ErrInvalid
	}
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := p.pointAdministrator(tx); err != nil {
			return err
		}
		if _, err := authorize(tx, teamID, p, RoleAdmin); err != nil {
			return err
		}
		query := tx.Table("dxtv_team_point_events AS e").Where("e.team_id = ?", teamID)
		result.Snapshot = filter.Snapshot
		if result.Snapshot == 0 {
			if err := query.Session(&gorm.Session{}).Select("COALESCE(MAX(e.rowid),0)").Scan(&result.Snapshot).Error; err != nil {
				return err
			}
		}
		query = query.Where("e.rowid <= ?", result.Snapshot)
		if filter.Kind != "" {
			query = query.Where("e.kind = ?", filter.Kind)
		}
		if filter.MemberID != "" {
			query = query.Where("e.member_id = ?", filter.MemberID)
		}
		if filter.EventID != "" {
			query = query.Where("e.id = ?", filter.EventID)
		}
		if !filter.From.IsZero() {
			query = query.Where("e.created_at >= ?", filter.From.UTC())
		}
		if !filter.Until.IsZero() {
			query = query.Where("e.created_at < ?", filter.Until.UTC())
		}
		if err := query.Session(&gorm.Session{}).Count(&result.Total).Error; err != nil {
			return err
		}
		// Join by persisted team-scoped identities. Never project task input, provider credentials or media URLs.
		fields := strings.Join([]string{
			"e.id,e.kind,e.amount,e.note,e.created_at,e.source_event_id,e.corrected_total,e.member_id",
			"COALESCE(NULLIF(u.display_name,''), NULLIF(a.display_name,''), CASE WHEN e.actor_id = ? THEN '工作区所有者' ELSE e.actor_id END) AS actor_name",
			"m.display_name AS member_name,c.task_id,c.canvas_id,c.node_id,c.model_key,c.status AS charge_status,c.points AS charge_points",
			"canvas.title AS canvas_title,(canvas.id IS NOT NULL) AS canvas_available,t.status AS task_status",
			"CASE WHEN e.kind='grant' THEN e.amount+(SELECT COALESCE(SUM(x.amount),0) FROM dxtv_team_point_events x WHERE x.team_id=e.team_id AND x.source_event_id=e.id AND x.kind='grant_correction') END AS effective_total",
		}, ",")
		return query.Select(fields, p.WorkspaceID).
			Joins("LEFT JOIN dxtv_team_members m ON m.team_id=e.team_id AND m.id=e.member_id").
			Joins("LEFT JOIN dxtv_team_members a ON a.team_id=e.team_id AND a.id=e.actor_id").
			Joins("LEFT JOIN dxtv_team_users u ON u.id=e.actor_id").
			Joins("LEFT JOIN dxtv_team_generation_charges c ON c.team_id=e.team_id AND c.id=e.charge_id AND c.id<>''").
			Joins("LEFT JOIN canvas_projects canvas ON canvas.user_id=e.team_id AND canvas.id=c.canvas_id").
			Joins("LEFT JOIN tasks t ON t.user_id=e.team_id AND t.id=c.task_id").
			Order("e.created_at DESC,e.id DESC").Offset((filter.Page - 1) * filter.Size).Limit(filter.Size).Scan(&result.Items).Error
	})
	return result, err
}

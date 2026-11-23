package model

import "time"

type TeamCanvasCopyReceipt struct {
	ID             string `gorm:"primaryKey;size:36"`
	TeamID         string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_copy_operation,priority:1"`
	MemberID       string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_copy_operation,priority:2"`
	OperationID    string `gorm:"not null;size:128;uniqueIndex:idx_team_canvas_copy_operation,priority:3"`
	RequestHash    string `gorm:"not null;size:64"`
	SourceCanvasID string `gorm:"not null;size:80"`
	TargetCanvasID string `gorm:"not null;size:80;uniqueIndex:idx_team_canvas_copy_target"`
	ResultJSON     string `gorm:"not null;type:text"`
	CreatedAt      time.Time
}

func (TeamCanvasCopyReceipt) TableName() string { return "team_canvas_copy_receipts" }

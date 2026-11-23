package model

import "time"

type TeamCanvasStoryboardRun struct {
	ID              string `gorm:"primaryKey;size:36"`
	TeamID          string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_storyboard_operation,priority:1"`
	MemberID        string `gorm:"not null;size:36"`
	OperationID     string `gorm:"not null;size:128;uniqueIndex:idx_team_canvas_storyboard_operation,priority:2"`
	CanvasID        string `gorm:"not null;size:80"`
	NodeID          string `gorm:"not null;size:80"`
	CanvasRevision  int64  `gorm:"not null"`
	ContextHash     string `gorm:"not null;size:64"`
	RowsHash        string `gorm:"not null;size:64"`
	ChargeID        string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_storyboard_charge"`
	TaskID          string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_storyboard_task"`
	AppliedRevision int64  `gorm:"not null;default:0"`
	ResultHash      string `gorm:"not null;size:64;default:''"`
	CreatedAt       time.Time
	UpdatedAt       time.Time
}

func (TeamCanvasStoryboardRun) TableName() string { return "team_canvas_storyboard_runs" }

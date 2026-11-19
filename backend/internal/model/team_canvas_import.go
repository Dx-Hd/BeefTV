package model

import "time"

type TeamCanvasImport struct {
	ID          string `gorm:"primaryKey;size:36"`
	TeamID      string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_import_operation,priority:1"`
	MemberID    string `gorm:"not null;size:36;uniqueIndex:idx_team_canvas_import_operation,priority:2"`
	OperationID string `gorm:"not null;size:128;uniqueIndex:idx_team_canvas_import_operation,priority:3"`
	ContentHash string `gorm:"not null;size:64"`
	Status      string `gorm:"not null;size:24"`
	ResultJSON  string `gorm:"type:text;not null"`
	StagingJSON string `gorm:"type:text;not null"`
	CreatedAt   time.Time
	UpdatedAt   time.Time
}

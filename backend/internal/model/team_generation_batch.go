package model

import "time"

type TeamGenerationBatch struct {
	ID          string `gorm:"primaryKey;size:36"`
	TeamID      string `gorm:"not null;size:36;uniqueIndex:idx_dxtv_team_batch_op,priority:1"`
	MemberID    string `gorm:"not null;size:36"`
	OperationID string `gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_batch_op,priority:2"`
	RequestHash string `gorm:"not null;size:64"`
	CanvasID    string `gorm:"not null;size:80"`
	Points      int64  `gorm:"not null"`
	ChargeIDs   string `gorm:"not null;type:text"`
	CreatedAt   time.Time
}

func (TeamGenerationBatch) TableName() string { return "dxtv_team_generation_batches" }

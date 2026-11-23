package model

import "time"

type TeamUpscaleSubmission struct {
	TaskID            string    `gorm:"primaryKey;size:36"`
	ChargeID          string    `gorm:"not null;size:36;uniqueIndex"`
	TeamID            string    `gorm:"not null;size:36"`
	MemberID          string    `gorm:"not null;size:36"`
	CanvasID          string    `gorm:"not null;size:80"`
	ProcessorNodeID   string    `gorm:"not null;size:80"`
	SourceNodeID      string    `gorm:"not null;size:80"`
	OutputNodeID      string    `gorm:"not null;size:80"`
	ResourceID        string    `gorm:"not null;size:36"`
	SourceSHA256      string    `gorm:"not null;size:64"`
	SourceMIME        string    `gorm:"not null;size:120"`
	SourceSize        int64     `gorm:"not null"`
	SourceWidth       int64     `gorm:"not null"`
	SourceHeight      int64     `gorm:"not null"`
	SourceDurationMs  int64     `gorm:"not null"`
	MediaType         string    `gorm:"not null;size:16"`
	Mode              string    `gorm:"not null;size:32"`
	Model             string    `gorm:"not null;size:120"`
	ModelID           string    `gorm:"not null;size:120"`
	Scale             int       `gorm:"not null"`
	OutputFormat      string    `gorm:"not null;size:16"`
	CanvasRevision    int64     `gorm:"not null"`
	RateRevision      int64     `gorm:"not null"`
	Points            int64     `gorm:"not null"`
	RequestHash       string    `gorm:"not null;size:64"`
	ChargeFingerprint string    `gorm:"not null;size:64"`
	RouteRun          int       `gorm:"not null"`
	CreatedAt         time.Time `gorm:"not null"`
}

func (TeamUpscaleSubmission) TableName() string { return "dxtv_team_upscale_submissions" }

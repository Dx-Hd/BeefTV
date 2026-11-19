package artcritique

import "time"

type Run struct {
	ID                string `gorm:"primaryKey;size:36"`
	TeamID            string `gorm:"not null;size:36;uniqueIndex:idx_art_run_identity,priority:1"`
	MemberID          string `gorm:"not null;size:36"`
	ClientRunID       string `gorm:"not null;size:80;uniqueIndex:idx_art_run_identity,priority:2"`
	CanvasID          string `gorm:"not null;size:80"`
	CanvasRevision    int64  `gorm:"not null"`
	NodeID            string `gorm:"not null;size:80"`
	SourceNodeID      string `gorm:"not null;size:80"`
	ResourceID        string `gorm:"not null;size:36"`
	ContentSHA256     string `gorm:"not null;size:64"`
	ModelKey          string `gorm:"not null;size:240"`
	ConfigRevision    int64  `gorm:"not null"`
	Status            string `gorm:"not null;size:24"`
	DeliverySHA256    string `gorm:"not null;size:64;default:''"`
	DeliveredRevision int64  `gorm:"not null;default:0"`
	CreatedAt         time.Time
	UpdatedAt         time.Time
}

func (Run) TableName() string { return "dxtv_team_art_critique_runs" }

type Stage struct {
	ID                string `gorm:"primaryKey;size:36"`
	TeamID            string `gorm:"not null;size:36;uniqueIndex:idx_art_stage_operation,priority:1"`
	MemberID          string `gorm:"not null;size:36"`
	RunID             string `gorm:"not null;size:36;uniqueIndex:idx_art_run_stage,priority:1"`
	Name              string `gorm:"not null;size:48;uniqueIndex:idx_art_run_stage,priority:2"`
	OperationID       string `gorm:"not null;size:128;uniqueIndex:idx_art_stage_operation,priority:2"`
	RequestJSON       string `gorm:"not null;type:text"`
	RequestHash       string `gorm:"not null;size:64"`
	RequestSHA256     string `gorm:"not null;size:64"`
	TargetSHA256      string `gorm:"not null;size:64"`
	HeadersSHA256     string `gorm:"not null;size:64"`
	Confirmation      string `gorm:"not null;size:64"`
	RateRevision      int64  `gorm:"not null"`
	Points            int64  `gorm:"not null"`
	ChargeID          string `gorm:"not null;size:36;uniqueIndex:idx_art_stage_charge"`
	ChargeFingerprint string `gorm:"not null;size:64"`
	TaskID            string `gorm:"not null;size:36;uniqueIndex:idx_art_stage_task"`
	State             string `gorm:"not null;size:24"`
	SendToken         string `gorm:"not null;size:36;default:''"`
	ResponseJSON      string `gorm:"not null;type:text;default:''"`
	ResponseSHA256    string `gorm:"not null;size:64;default:''"`
	CreatedAt         time.Time
	UpdatedAt         time.Time
}

func (Stage) TableName() string { return "dxtv_team_art_critique_stages" }

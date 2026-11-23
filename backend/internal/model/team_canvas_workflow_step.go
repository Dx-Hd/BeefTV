package model

import "time"

type TeamCanvasWorkflowRunStep struct {
	ID                     string `gorm:"primaryKey;size:36"`
	TeamID                 string `gorm:"not null;size:36;uniqueIndex:idx_dxtv_team_wf_step_sequence,priority:1;uniqueIndex:idx_dxtv_team_wf_step_node,priority:1;uniqueIndex:idx_dxtv_team_wf_step_operation,priority:1"`
	RunID                  string `gorm:"not null;size:36;uniqueIndex:idx_dxtv_team_wf_step_sequence,priority:2;uniqueIndex:idx_dxtv_team_wf_step_node,priority:2"`
	Sequence               int    `gorm:"not null;uniqueIndex:idx_dxtv_team_wf_step_sequence,priority:3"`
	NodeID                 string `gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_wf_step_node,priority:3"`
	NodeTitle              string `gorm:"not null"`
	NodeJSON               string `gorm:"not null;type:text"`
	CanvasNodeID           string `gorm:"not null;size:80"`
	PreviousCanvasNodeID   string `gorm:"size:80"`
	StepOperationID        string `gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_wf_step_operation,priority:2"`
	Status                 string `gorm:"not null;size:32;index"`
	CanvasRevision         int64  `gorm:"not null"`
	DeliveryCanvasRevision int64  `gorm:"not null"`
	ConfirmedPoints        int64  `gorm:"not null"`
	ConfigRevision         int64  `gorm:"not null"`
	RateRevision           int64  `gorm:"not null"`
	ChargeID               string `gorm:"size:36"`
	TaskID                 string `gorm:"size:36"`
	ResourceID             string `gorm:"size:80"`
	ResourceFingerprint    string `gorm:"size:64"`
	ReferenceResourceID    string `gorm:"size:80"`
	ReferenceFingerprint   string `gorm:"size:64"`
	Error                  string `gorm:"type:text"`
	CreatedAt              time.Time
	UpdatedAt              time.Time
}

func (TeamCanvasWorkflowRunStep) TableName() string { return "dxtv_team_canvas_workflow_run_steps" }

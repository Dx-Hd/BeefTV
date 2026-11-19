package model

import "time"

type TeamCanvasWorkflowRun struct {
	ID                   string `gorm:"primaryKey;size:36"`
	TeamID               string `gorm:"not null;size:36;index;uniqueIndex:idx_dxtv_team_workflow_run_intent,priority:1;uniqueIndex:idx_dxtv_team_workflow_run_step,priority:1"`
	MemberID             string `gorm:"not null;size:36;uniqueIndex:idx_dxtv_team_workflow_run_intent,priority:2"`
	ClientOperationID    string `gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_workflow_run_intent,priority:3"`
	RequestHash          string `gorm:"not null;size:64"`
	CanvasID             string `gorm:"not null;size:80;index:idx_dxtv_team_workflow_instance,priority:1"`
	InstanceID           string `gorm:"not null;size:80;index:idx_dxtv_team_workflow_instance,priority:2"`
	TemplateID           string `gorm:"not null;size:36"`
	TemplateRevision     int    `gorm:"not null"`
	TemplateName         string `gorm:"not null"`
	SourceCanvasRevision int64  `gorm:"not null"`
	CanvasRevision       int64  `gorm:"not null"`
	NodeID               string `gorm:"not null;size:128"`
	NodeTitle            string `gorm:"not null"`
	CanvasNodeID         string `gorm:"not null;size:80"`
	StepOperationID      string `gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_workflow_run_step,priority:2"`
	Status               string `gorm:"not null;size:32;index"`
	ConfirmedPoints      int64  `gorm:"not null"`
	ConfigRevision       int64  `gorm:"not null"`
	RateRevision         int64  `gorm:"not null"`
	ChargeID             string `gorm:"size:36"`
	TaskID               string `gorm:"size:36"`
	ResourceID           string `gorm:"size:80"`
	Error                string `gorm:"type:text"`
	CreatedAt            time.Time
	UpdatedAt            time.Time
}

func (TeamCanvasWorkflowRun) TableName() string { return "dxtv_team_canvas_workflow_runs" }

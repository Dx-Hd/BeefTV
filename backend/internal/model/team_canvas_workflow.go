package model

import "time"

type TeamCanvasWorkflow struct {
	ID              string `gorm:"primaryKey;size:36"`
	TeamID          string `gorm:"not null;size:36;index"`
	CreatorMemberID string `gorm:"not null;size:36"`
	Revision        int    `gorm:"not null"`
	Name            string
	Description     string
	DefinitionJSON  string `gorm:"type:text"`
	CreatedAt       time.Time
	UpdatedAt       time.Time
}

func (TeamCanvasWorkflow) TableName() string { return "dxtv_team_canvas_workflows" }

type TeamCanvasWorkflowRevision struct {
	TemplateID     string `gorm:"primaryKey;size:36"`
	Revision       int    `gorm:"primaryKey"`
	TeamID         string `gorm:"not null;size:36;index"`
	Name           string
	Description    string
	DefinitionJSON string `gorm:"type:text"`
}

func (TeamCanvasWorkflowRevision) TableName() string { return "dxtv_team_canvas_workflow_revisions" }

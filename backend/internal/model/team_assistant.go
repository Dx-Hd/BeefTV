package model

import "time"

type TeamAssistantTurn struct {
	ID         string `gorm:"primaryKey;size:64"`
	TeamID     string `gorm:"not null;size:36;index:idx_team_assistant_turn_scope,priority:1"`
	MemberID   string `gorm:"not null;size:36;index:idx_team_assistant_turn_scope,priority:2"`
	CanvasID   string `gorm:"not null;size:80;index:idx_team_assistant_turn_scope,priority:3"`
	Permission string `gorm:"not null;size:16"`
	State      string `gorm:"not null;size:16"`
	CreatedAt  time.Time
	UpdatedAt  time.Time
}

func (TeamAssistantTurn) TableName() string { return "dxtv_team_assistant_turns" }

type TeamAssistantOperation struct {
	TurnID           string `gorm:"primaryKey;size:64"`
	OperationID      string `gorm:"primaryKey;size:128"`
	Operation        string `gorm:"not null;size:80"`
	PayloadHash      string `gorm:"not null;size:64"`
	ExpectedRevision int64  `gorm:"not null"`
	CreatedAt        time.Time
}

func (TeamAssistantOperation) TableName() string { return "dxtv_team_assistant_operations" }

type TeamAssistantReceipt struct {
	TurnID           string `gorm:"primaryKey;size:64"`
	OperationID      string `gorm:"primaryKey;size:128"`
	Operation        string `gorm:"not null;size:80"`
	PayloadHash      string `gorm:"not null;size:64"`
	ExpectedRevision int64  `gorm:"not null"`
	ResultJSON       string `gorm:"not null;type:text"`
	CreatedAt        time.Time
}

func (TeamAssistantReceipt) TableName() string { return "dxtv_team_assistant_receipts" }

type TeamAssistantModelProposal struct {
	TurnID             string `gorm:"primaryKey;size:64"`
	CallID             string `gorm:"primaryKey;size:128"`
	ModelKey           string `gorm:"not null;size:240"`
	PromptHash         string `gorm:"not null;size:64"`
	InputFingerprint   string `gorm:"not null;size:64"`
	RequestFingerprint string `gorm:"not null;size:64"`
	TargetFingerprint  string `gorm:"not null;size:64"`
	HeaderFingerprint  string `gorm:"not null;size:64"`
	CanvasRevision     int64  `gorm:"not null"`
	ConfigRevision     int64  `gorm:"not null"`
	RateRevision       int64  `gorm:"not null"`
	Points             int64  `gorm:"not null"`
	MaxOutputTokens    int    `gorm:"not null"`
	State              string `gorm:"not null;size:32"`
	CreatedAt          time.Time
	UpdatedAt          time.Time
}

func (TeamAssistantModelProposal) TableName() string { return "dxtv_team_assistant_model_proposals" }

type TeamAssistantModelCall struct {
	TurnID       string    `json:"-" gorm:"primaryKey;size:64"`
	CallID       string    `json:"-" gorm:"primaryKey;size:128"`
	TeamID       string    `json:"-" gorm:"not null;size:36;index:idx_team_assistant_call_scope,priority:1"`
	MemberID     string    `json:"-" gorm:"not null;size:36;index:idx_team_assistant_call_scope,priority:2"`
	CanvasID     string    `json:"-" gorm:"not null;size:80"`
	SessionHash  string    `json:"-" gorm:"not null;size:64"`
	TaskID       string    `json:"-" gorm:"not null;size:36;uniqueIndex"`
	ChargeID     string    `json:"-" gorm:"not null;size:36;uniqueIndex"`
	State        string    `json:"-" gorm:"not null;size:24"`
	SendToken    string    `json:"-" gorm:"not null;size:36;default:''"`
	ResponseType string    `json:"-" gorm:"size:120"`
	ResponseHash string    `json:"-" gorm:"size:64"`
	ResponseBody string    `json:"-" gorm:"type:text"`
	CreatedAt    time.Time `json:"-"`
	UpdatedAt    time.Time `json:"-"`
}

func (TeamAssistantModelCall) TableName() string { return "dxtv_team_assistant_model_calls" }

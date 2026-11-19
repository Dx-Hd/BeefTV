package model

import "time"

const (
	TeamTextReady    = "ready"
	TeamTextSending  = "sending"
	TeamTextNotSent  = "not_sent"
	TeamTextUnknown  = "unknown"
	TeamTextReceived = "received"
)

type TeamTextSubmission struct {
	TaskID             string    `json:"-" gorm:"primaryKey;size:36"`
	TeamID             string    `json:"-" gorm:"not null;size:36;index"`
	ChargeID           string    `json:"-" gorm:"not null;size:36;uniqueIndex"`
	RouteRun           int       `json:"-" gorm:"not null"`
	ChargeFingerprint  string    `json:"-" gorm:"not null;size:64"`
	InputFingerprint   string    `json:"-" gorm:"not null;size:64"`
	RequestFingerprint string    `json:"-" gorm:"not null;size:64"`
	TargetFingerprint  string    `json:"-" gorm:"not null;size:64"`
	HeaderFingerprint  string    `json:"-" gorm:"not null;size:64"`
	MaxOutputTokens    int       `json:"-" gorm:"not null"`
	State              string    `json:"-" gorm:"not null;size:24;index"`
	SendToken          string    `json:"-" gorm:"not null;size:36;default:''"`
	ResultJSON         string    `json:"-" gorm:"type:text"`
	CreatedAt          time.Time `json:"-"`
	UpdatedAt          time.Time `json:"-"`
}

func (TeamTextSubmission) TableName() string { return "dxtv_team_text_submissions" }

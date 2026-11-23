package model

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"time"
)

const (
	TeamTranscriptionReady    = "ready"
	TeamTranscriptionSending  = "sending"
	TeamTranscriptionNotSent  = "not_sent"
	TeamTranscriptionUnknown  = "unknown"
	TeamTranscriptionReceived = "received"
)

type TeamTranscriptionQuote struct {
	ID                    string    `gorm:"primaryKey;size:36"`
	TeamID                string    `gorm:"not null;size:36;index:idx_team_transcription_quote_scope,priority:1"`
	MemberID              string    `gorm:"not null;size:36;index:idx_team_transcription_quote_scope,priority:2"`
	OperationID           string    `gorm:"not null;size:128"`
	CanvasID              string    `gorm:"not null;size:80;index:idx_team_transcription_quote_scope,priority:3"`
	NodeID                string    `gorm:"not null;size:80"`
	ResourceID            string    `gorm:"not null;size:36"`
	CanvasRevision        int64     `gorm:"not null"`
	ResourceFingerprint   string    `gorm:"not null;size:64"`
	SourceSHA256          string    `gorm:"not null;size:64"`
	AudioSHA256           string    `gorm:"not null;size:64"`
	AudioSamples          int64     `gorm:"not null"`
	Language              string    `gorm:"not null;size:32"`
	ModelID               string    `gorm:"not null;size:240"`
	ConnectionFingerprint string    `gorm:"not null;size:64"`
	TargetFingerprint     string    `gorm:"not null;size:64"`
	CatalogRevision       int64     `gorm:"not null"`
	RateRevision          int64     `gorm:"not null"`
	PointsPerMinute       int64     `gorm:"not null"`
	Points                int64     `gorm:"not null"`
	ExpiresAt             time.Time `gorm:"not null;index"`
	CreatedAt             time.Time
}

func (TeamTranscriptionQuote) TableName() string { return "team_transcription_quotes" }

func TeamTranscriptionQuoteFingerprint(quote TeamTranscriptionQuote) string {
	quote.CreatedAt = time.Time{}
	quote.ExpiresAt = quote.ExpiresAt.UTC()
	body, _ := json.Marshal(quote)
	digest := sha256.Sum256(body)
	return hex.EncodeToString(digest[:])
}

type TeamTranscriptionSubmission struct {
	TaskID            string `gorm:"primaryKey;size:36"`
	ChargeID          string `gorm:"not null;size:36;uniqueIndex"`
	QuoteID           string `gorm:"not null;size:36;uniqueIndex"`
	TeamID            string `gorm:"not null;size:36;uniqueIndex:idx_team_transcription_operation,priority:1;index:idx_team_transcription_state,priority:1"`
	MemberID          string `gorm:"not null;size:36;uniqueIndex:idx_team_transcription_operation,priority:2"`
	OperationID       string `gorm:"not null;size:128;uniqueIndex:idx_team_transcription_operation,priority:3"`
	CanvasID          string `gorm:"not null;size:80"`
	NodeID            string `gorm:"not null;size:80"`
	RouteRun          int    `gorm:"not null"`
	RequestHash       string `gorm:"not null;size:64"`
	QuoteFingerprint  string `gorm:"not null;size:64"`
	ChargeFingerprint string `gorm:"not null;size:64"`
	State             string `gorm:"not null;size:24;index:idx_team_transcription_state,priority:2"`
	SendToken         string `gorm:"not null;size:36;default:''"`
	ResultJSON        string `gorm:"type:text"`
	CreatedAt         time.Time
	UpdatedAt         time.Time
}

func (TeamTranscriptionSubmission) TableName() string { return "team_transcription_submissions" }

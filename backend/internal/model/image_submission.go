package model

import "time"

const (
	TeamSendUncertain = "uncertain"
	TeamSendNotSent   = "not_sent"
)

// ImageSubmission records a media send. Replayable requests keep their exact
// encrypted wire request separately; one-shot team sends contain no body.
// These fields are never exposed by the task API.
type ImageSubmission struct {
	AttemptID         string     `gorm:"primaryKey;size:36" json:"-"`
	TaskID            string     `gorm:"size:36;index" json:"-"`
	UserID            string     `gorm:"size:36;index" json:"-"`
	RequestCipher     string     `gorm:"type:text" json:"-"`
	QueryCipher       string     `gorm:"type:text" json:"-"`
	SendCount         int        `json:"-"`
	ResponseAccepted  bool       `json:"-"`
	TeamSendToken     string     `gorm:"size:64;not null;default:''" json:"-"`
	TeamSendExpiresAt *time.Time `json:"-"`
	TeamSendState     string     `gorm:"size:24;not null;default:''" json:"-"`
	CreatedAt         time.Time  `json:"-"`
}

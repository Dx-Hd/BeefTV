package repository

import (
	"encoding/json"
	"errors"
	"strings"

	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

var ErrTaskRetryGuardRequired = errors.New("task retry admission guard is required")

type TaskAdmissionGuard func(*gorm.DB, *model.Task) error

func taskRequiresRetryAdmissionGuard(input string) bool {
	var probe struct {
		Metadata map[string]json.RawMessage `json:"metadata"`
	}
	if json.Unmarshal([]byte(input), &probe) != nil {
		return false
	}
	for _, key := range []string{"retryOf", "retryOutcome", "retryInputHash"} {
		value := strings.TrimSpace(string(probe.Metadata[key]))
		if value == "" || value == "null" {
			continue
		}
		if key == "retryOf" {
			var id string
			if json.Unmarshal(probe.Metadata[key], &id) == nil && strings.TrimSpace(id) == "" {
				continue
			}
		}
		return true
	}
	return false
}

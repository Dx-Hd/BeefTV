package operations

import (
	"bytes"
	"encoding/json"
)

func SanitizeTeamAssistantDocument(raw json.RawMessage) (json.RawMessage, error) {
	var value any
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := decoder.Decode(&value); err != nil {
		return nil, err
	}
	return json.Marshal(sanitizeForClient(value))
}

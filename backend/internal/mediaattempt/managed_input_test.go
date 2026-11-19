package mediaattempt

import (
	"encoding/json"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/localcrypto"
	"infinite-canvas/backend/internal/model"
)

func TestManagedTaskInputComparesEncryptedAndExecutingSnapshots(t *testing.T) {
	codec := localcrypto.TaskCodec{DataDir: t.TempDir()}
	input := map[string]any{"config": map[string]any{"apiKey": "synthetic-key"}, "prompt": "original", "number": json.Number("1")}
	if err := codec.Protect(input); err != nil {
		t.Fatal(err)
	}
	encoded, err := json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	stored := model.Task{ID: "task", UserID: "team", RouteRun: 1, InputJSON: string(encoded)}
	plain, err := codec.DecryptInputJSON(stored.InputJSON)
	if err != nil || plain == stored.InputJSON {
		t.Fatal("fixture did not encrypt its credential")
	}
	executing := stored
	executing.InputJSON = plain
	s := New(Dependencies{Secrets: codec})
	if !s.sameManagedTaskInput(stored, executing) {
		t.Fatal("worker decryption changed the admitted request")
	}
	changedTask := executing
	changedTask.ProjectID = "different-canvas"
	if s.sameManagedTaskInput(stored, changedTask) {
		t.Fatal("changed task target was accepted")
	}
	executing.InputJSON = strings.Replace(plain, `"original"`, `"changed"`, 1)
	if s.sameManagedTaskInput(stored, executing) {
		t.Fatal("changed executing request was accepted")
	}
	executing = stored
	stored.InputJSON += " "
	if s.sameManagedTaskInput(stored, executing) {
		t.Fatal("changed persisted snapshot was accepted")
	}
	input["number"] = json.Number("9007199254740993")
	encoded, err = json.Marshal(input)
	if err != nil {
		t.Fatal(err)
	}
	stored.InputJSON = string(encoded)
	executing.InputJSON, err = codec.DecryptInputJSON(stored.InputJSON)
	if err != nil {
		t.Fatal(err)
	}
	if !s.sameManagedTaskInput(stored, executing) {
		t.Fatal("worker decryption must preserve large integers")
	}
	executing.InputJSON = strings.Replace(executing.InputJSON, "9007199254740993", "9007199254740992", 1)
	if s.sameManagedTaskInput(stored, executing) {
		t.Fatal("lossy numeric conversion was accepted")
	}
}

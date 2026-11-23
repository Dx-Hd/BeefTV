package task

import (
	"encoding/json"
	"testing"

	"infinite-canvas/backend/internal/model"
)

func TestCharacterRecreationComparesStoredRequestAndRejectsUnprovenMedia(t *testing.T) {
	for _, tc := range []struct {
		name              string
		mode              string
		change            func(map[string]any, *CreateRequest)
		media             bool
		removeOldVersions bool
		allow             bool
	}{
		{name: "same character text", allow: true},
		{name: "changed prompt", change: func(input map[string]any, req *CreateRequest) {
			input["prompt"] = "different"
			req.Prompt = "different"
		}},
		{name: "changed model", change: func(input map[string]any, req *CreateRequest) {
			input["config"].(map[string]any)["model"] = "other"
			req.Model = "other"
		}},
		{name: "changed character version", change: func(input map[string]any, _ *CreateRequest) {
			input["metadata"].(map[string]any)["resolvedCharacterVersions"] = []any{map[string]any{"assetId": "role", "versionId": "new"}}
		}},
		{name: "changed precise numeric parameter", change: func(input map[string]any, _ *CreateRequest) {
			input["config"].(map[string]any)["seed"] = json.Number("9007199254740992")
		}},
		{name: "removed character", change: func(input map[string]any, _ *CreateRequest) {
			input["metadata"].(map[string]any)["resolvedCharacterVersions"] = []any{}
		}},
		{name: "same audio voice", mode: "audio", allow: true},
		{name: "changed audio voice", mode: "audio", change: func(input map[string]any, _ *CreateRequest) {
			input["metadata"].(map[string]any)["resolvedCharacterVoiceKey"] = "other"
		}},
		{name: "same media identity without historical bytes", media: true},
		{name: "historical media without character snapshot", media: true, removeOldVersions: true},
		{name: "changed media", media: true, change: func(input map[string]any, _ *CreateRequest) {
			input["referenceImages"] = []any{map[string]any{"storageKey": "resource:different"}}
		}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			svc, db, parent, _ := retrySQLiteFixture(t, nil)
			mode := tc.mode
			if mode == "" {
				mode = "text"
			}
			metadata := map[string]any{"nodeId": "target", "resolvedCharacterVersions": []any{map[string]any{"assetId": "role", "versionId": "v1"}}}
			if tc.removeOldVersions {
				delete(metadata, "resolvedCharacterVersions")
			}
			if mode == "audio" {
				metadata["resolvedCharacterVoiceKey"] = "voice-v1"
			}
			input := map[string]any{"mode": mode, "prompt": "original", "config": map[string]any{"model": "fixture"}, "metadata": metadata}
			if tc.name == "changed precise numeric parameter" {
				input["config"].(map[string]any)["seed"] = json.Number("9007199254740993")
			}
			if tc.media {
				input["referenceImages"] = []any{map[string]any{"storageKey": "resource:original"}}
				seedSQLiteUser(t, db, "owner", "", "original", "image/png")
			}
			encoded, _ := json.Marshal(input)
			updates := map[string]any{"type": "canvas_" + mode, "operation": mode, "prompt": "original", "model": "fixture", "input_json": string(encoded)}
			if err := db.Model(&model.Task{}).Where("id = ?", parent.ID).Updates(updates).Error; err != nil {
				t.Fatal(err)
			}
			if err := db.First(&parent, "id = ?", parent.ID).Error; err != nil {
				t.Fatal(err)
			}
			// Normalize into an independent request to model a browser reconstruction.
			var requestInput map[string]any
			if err := json.Unmarshal(encoded, &requestInput); err != nil {
				t.Fatal(err)
			}
			requestMeta := requestInput["metadata"].(map[string]any)
			requestMeta["retryOf"] = parent.ID
			requestMeta["clientOperationId"] = "retry:character"
			requestMeta["retryInputHash"] = RetryInputHash(parent)
			requestMeta["retryOutcome"] = map[string]any{"phase": "failed", "regenerate": "allowed", "reason": "task_failed"}
			req := CreateRequest{Type: parent.Type, ProjectID: parent.ProjectID, Operation: mode, Prompt: "original", Model: "fixture", Input: requestInput}
			if tc.change != nil {
				tc.change(requestInput, &req)
			}
			_, err := svc.CreateTask("owner", req)
			if (err == nil) != tc.allow {
				t.Fatalf("allow=%t, got %v", tc.allow, err)
			}
			want := int64(1)
			if tc.allow {
				want++
			}
			if count := countTasks(t, db, "owner"); count != want {
				t.Fatalf("task count=%d, want=%d", count, want)
			}
		})
	}
}

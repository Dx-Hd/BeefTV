package taskdelivery

import (
	"encoding/json"
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/emotion"
	"infinite-canvas/backend/internal/model"
	localtask "infinite-canvas/backend/internal/task"
)

// EmotionCompositeMedia materializes a final image without submitting another
// provider request. Implementations must recover the same identity on retry.
type EmotionCompositeMedia interface {
	CompositeEmotionArtifact(userID, generatedResourceID, identity string, spec emotion.Spec) (*model.Resource, error)
}

func emotionSpec(task model.Task) (*emotion.Spec, error) {
	var input struct {
		Metadata map[string]json.RawMessage `json:"metadata"`
	}
	if err := json.Unmarshal([]byte(task.InputJSON), &input); err != nil {
		return nil, nil // Other task types can use non-JSON input.
	}
	raw, present := input.Metadata["emotionComposite"]
	if !present {
		return nil, nil
	}
	var spec emotion.Spec
	if task.Type != "canvas_image" || json.Unmarshal(raw, &spec) != nil || spec.Validate() != nil || strings.TrimSpace(spec.SourceResourceID) != spec.SourceResourceID {
		return nil, fmt.Errorf("invalid emotion composite specification")
	}
	return &spec, nil
}

func (d *Deliverer) compositeEmotion(task model.Task, spec *emotion.Spec, outputs []localtask.CanonicalOutput) error {
	if spec == nil {
		return nil
	}
	if len(outputs) != 1 || outputs[0].MediaType != "image" {
		return fmt.Errorf("emotion task did not produce one image")
	}
	if localtask.OutputSettled(outputs[0]) {
		return nil
	}
	if outputs[0].ResourceID == "" {
		return fmt.Errorf("emotion image is not ready for composition")
	}
	composer, ok := d.media.(EmotionCompositeMedia)
	if !ok {
		return fmt.Errorf("emotion image composition is unavailable")
	}
	resource, err := composer.CompositeEmotionArtifact(task.UserID, outputs[0].ResourceID, fmt.Sprintf("%s:%d:emotion", task.ID, outputs[0].OutputIndex), *spec)
	if err != nil {
		return err
	}
	if resource == nil || strings.TrimSpace(resource.ID) == "" || resource.UserID != task.UserID || resource.Kind != "image" || resource.Status != model.ResourceStatusReady {
		return fmt.Errorf("emotion image composition returned an invalid resource")
	}
	outputs[0].ResourceID = resource.ID
	outputs[0].ProviderArtifactRef = "resource:" + resource.ID
	return nil
}

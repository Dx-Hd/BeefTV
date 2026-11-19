package team

import (
	"encoding/json"

	"infinite-canvas/backend/internal/model"
)

// Reference snapshots are attached to the frozen step when the preceding
// outputs have been delivered, before this step can be quoted.
func workflowImageReferences(steps []model.TeamCanvasWorkflowRunStep, graph workflowImageGraph, step model.TeamCanvasWorkflowRunStep) ([]workflowImageReference, error) {
	var frozen frozenWorkflowImageNode
	if json.Unmarshal([]byte(step.NodeJSON), &frozen) != nil {
		return nil, ErrGenerationReview
	}
	parents := graph.Inputs[step.NodeID]
	var refs []workflowImageReference
	if frozen.Version >= 2 {
		refs = frozen.References
	} else if len(parents) == 1 {
		refs = []workflowImageReference{{NodeID: parents[0], CanvasID: step.PreviousCanvasNodeID, ResourceID: step.ReferenceResourceID, Fingerprint: step.ReferenceFingerprint}}
	}
	if len(refs) != len(parents) {
		return nil, ErrGenerationReview
	}
	for index, ref := range refs {
		var parent *model.TeamCanvasWorkflowRunStep
		for i := range steps {
			if steps[i].NodeID == parents[index] {
				parent = &steps[i]
				break
			}
		}
		if parent == nil || parent.Sequence >= step.Sequence || ref.NodeID != parent.NodeID || ref.CanvasID != parent.CanvasNodeID || ref.ResourceID == "" || len(ref.Fingerprint) != 64 {
			return nil, ErrGenerationReview
		}
	}
	if len(refs) == 0 {
		if step.PreviousCanvasNodeID != "" || step.ReferenceResourceID != "" || step.ReferenceFingerprint != "" {
			return nil, ErrGenerationReview
		}
	} else if refs[0].CanvasID != step.PreviousCanvasNodeID || refs[0].ResourceID != step.ReferenceResourceID || refs[0].Fingerprint != step.ReferenceFingerprint {
		return nil, ErrGenerationReview
	}
	return refs, nil
}

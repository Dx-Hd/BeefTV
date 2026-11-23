package generation

import (
	"encoding/json"

	"infinite-canvas/backend/internal/model"
)

type workflowImageReference struct {
	NodeID      string `json:"nodeId"`
	CanvasID    string `json:"canvasNodeId"`
	ResourceID  string `json:"resourceId"`
	Fingerprint string `json:"fingerprint"`
}

type workflowImageFrozenReferences struct {
	Version    int                      `json:"workflowGraphVersion"`
	Parent     string                   `json:"parentNodeId"`
	Parents    []string                 `json:"parentNodeIds"`
	References []workflowImageReference `json:"references"`
}

func workflowImageReferences(step *model.TeamCanvasWorkflowRunStep) ([]workflowImageReference, int, error) {
	var frozen workflowImageFrozenReferences
	if step == nil || json.Unmarshal([]byte(step.NodeJSON), &frozen) != nil || frozen.Version < 0 || frozen.Version > 3 {
		return nil, 0, errTeamPricingMismatch
	}
	if frozen.Version < 2 {
		if len(frozen.Parents) != 0 || len(frozen.References) != 0 {
			return nil, 0, errTeamPricingMismatch
		}
		if step.PreviousCanvasNodeID == "" && step.ReferenceResourceID == "" && step.ReferenceFingerprint == "" {
			if frozen.Parent != "" {
				return nil, 0, errTeamPricingMismatch
			}
			return nil, frozen.Version, nil
		}
		if step.PreviousCanvasNodeID == "" || step.ReferenceResourceID == "" || len(step.ReferenceFingerprint) != 64 || (frozen.Version == 1 && frozen.Parent == "") {
			return nil, 0, errTeamPricingMismatch
		}
		return []workflowImageReference{{NodeID: frozen.Parent, CanvasID: step.PreviousCanvasNodeID, ResourceID: step.ReferenceResourceID, Fingerprint: step.ReferenceFingerprint}}, frozen.Version, nil
	}
	if len(frozen.Parents) != len(frozen.References) || (len(frozen.Parents) == 0 && (frozen.Parent != "" || step.PreviousCanvasNodeID != "" || step.ReferenceResourceID != "" || step.ReferenceFingerprint != "")) {
		return nil, 0, errTeamPricingMismatch
	}
	seenNodes := map[string]bool{}
	for i, ref := range frozen.References {
		if ref.NodeID == "" || ref.NodeID != frozen.Parents[i] || ref.CanvasID == "" || ref.ResourceID == "" || len(ref.Fingerprint) != 64 || seenNodes[ref.NodeID] {
			return nil, 0, errTeamPricingMismatch
		}
		seenNodes[ref.NodeID] = true
	}
	if len(frozen.References) > 0 {
		first := frozen.References[0]
		if frozen.Parent != first.NodeID || step.PreviousCanvasNodeID != first.CanvasID || step.ReferenceResourceID != first.ResourceID || step.ReferenceFingerprint != first.Fingerprint {
			return nil, 0, errTeamPricingMismatch
		}
	}
	return frozen.References, frozen.Version, nil
}

func matchWorkflowImageReferences(step *model.TeamCanvasWorkflowRunStep, keys []string) error {
	refs, _, err := workflowImageReferences(step)
	if err != nil || len(refs) != len(keys) {
		return errTeamPricingMismatch
	}
	for i, ref := range refs {
		if keys[i] != "resource:"+ref.ResourceID {
			return errTeamPricingMismatch
		}
	}
	return nil
}

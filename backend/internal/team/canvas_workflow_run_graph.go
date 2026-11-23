package team

import (
	"encoding/json"
	"reflect"
	"sort"
	"strings"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/model"
)

type workflowImageGraph struct {
	Order   []cw.Node
	Parents map[string]string
	Inputs  map[string][]string
	Outputs []string
	Text    *workflowTextGraphInput
}

type workflowImageReference struct {
	NodeID      string `json:"nodeId"`
	CanvasID    string `json:"canvasNodeId"`
	ResourceID  string `json:"resourceId"`
	Fingerprint string `json:"fingerprint"`
}

type frozenWorkflowImageNode struct {
	Version     int                      `json:"workflowGraphVersion"`
	Node        cw.Node                  `json:"node"`
	Parent      string                   `json:"parentNodeId,omitempty"`
	Parents     []string                 `json:"parentNodeIds,omitempty"`
	References  []workflowImageReference `json:"references,omitempty"`
	OutputIndex int                      `json:"outputIndex,omitempty"`
	Text        *workflowTextGraphInput  `json:"textInput,omitempty"`
}

func teamWorkflowImageGraph(definition cw.Definition) (workflowImageGraph, error) {
	images, input, err := splitWorkflowTextGraph(definition)
	if err != nil {
		return workflowImageGraph{}, err
	}
	order, err := cw.Validate(images)
	if err != nil {
		return workflowImageGraph{}, cw.BadRequest(err.Error())
	}
	if len(order) < 2 {
		return workflowImageGraph{}, cw.BadRequest("团队多步骤运行需要至少两个图片步骤")
	}
	graph := workflowImageGraph{Order: order, Parents: map[string]string{}, Inputs: map[string][]string{}, Outputs: append([]string{}, images.OutputNodeIDs...), Text: input}
	foundTextTarget := input == nil
	for _, node := range order {
		textBound := input != nil && input.Target == node.ID
		foundTextTarget = foundTextTarget || textBound
		if err := validateTeamWorkflowImageNode(node, textBound); err != nil {
			return workflowImageGraph{}, err
		}
		if node.UseDefault {
			return workflowImageGraph{}, cw.BadRequest("团队图片步骤不能包含预设素材")
		}
	}
	if !foundTextTarget {
		return workflowImageGraph{}, cw.BadRequest("文本输入必须连接图片提示词")
	}
	edges := append([]cw.Edge{}, images.Edges...)
	sort.SliceStable(edges, func(i, j int) bool { return edges[i].Order < edges[j].Order })
	for _, edge := range edges {
		if edge.FromPort != "output" || edge.ToPort != "referenceImages" {
			return workflowImageGraph{}, cw.BadRequest("图片步骤仅支持前序图片参考")
		}
		for _, parent := range graph.Inputs[edge.To] {
			if parent == edge.From {
				return workflowImageGraph{}, cw.BadRequest("图片步骤不能重复引用同一结果")
			}
		}
		graph.Inputs[edge.To] = append(graph.Inputs[edge.To], edge.From)
		if graph.Parents[edge.To] == "" {
			graph.Parents[edge.To] = edge.From
		}
	}
	return graph, nil
}

func frozenWorkflowImageGraph(steps []model.TeamCanvasWorkflowRunStep) (workflowImageGraph, error) {
	if len(steps) < 2 {
		return workflowImageGraph{}, ErrGenerationReview
	}
	graph := workflowImageGraph{Parents: map[string]string{}, Inputs: map[string][]string{}, Outputs: []string{}}
	outputs := make(map[int]string)
	indices := make(map[string]int, len(steps))
	canvasIDs := make(map[string]bool, len(steps))
	version := -1
	for i, step := range steps {
		var frozen frozenWorkflowImageNode
		if json.Unmarshal([]byte(step.NodeJSON), &frozen) != nil || (frozen.Version != 0 && frozen.Version != 1 && frozen.Version != 2 && frozen.Version != 3) {
			return workflowImageGraph{}, ErrGenerationReview
		}
		if version < 0 {
			version = frozen.Version
		}
		if frozen.Version != version {
			return workflowImageGraph{}, ErrGenerationReview
		}
		if version == 0 {
			if json.Unmarshal([]byte(step.NodeJSON), &frozen.Node) != nil {
				return workflowImageGraph{}, ErrGenerationReview
			}
			if i > 0 {
				frozen.Parent = steps[i-1].NodeID
			}
			if i == len(steps)-1 {
				frozen.OutputIndex = 1
			}
		}
		node := frozen.Node
		if frozen.Text != nil {
			if version != 3 || graph.Text != nil || frozen.Text.Target != node.ID || !workflowIdentifier(frozen.Text.CanvasNodeID, 80) || strings.TrimSpace(frozen.Text.Value) == "" || len(frozen.Text.Value) > 1<<20 {
				return workflowImageGraph{}, ErrGenerationReview
			}
			graph.Text = frozen.Text
		}
		if node.ID != step.NodeID || node.Title != step.NodeTitle || !workflowIdentifier(step.CanvasNodeID, 80) || canvasIDs[step.CanvasNodeID] || validateTeamWorkflowImageNode(node, frozen.Text != nil) != nil || node.UseDefault {
			return workflowImageGraph{}, ErrGenerationReview
		}
		if _, exists := indices[node.ID]; exists {
			return workflowImageGraph{}, ErrGenerationReview
		}
		parents := frozen.Parents
		if version < 2 {
			if len(parents) != 0 || len(frozen.References) != 0 {
				return workflowImageGraph{}, ErrGenerationReview
			}
			if frozen.Parent != "" {
				parents = []string{frozen.Parent}
			}
		}
		if (len(parents) == 0 && (frozen.Parent != "" || step.PreviousCanvasNodeID != "")) || (len(parents) > 0 && frozen.Parent != parents[0]) {
			return workflowImageGraph{}, ErrGenerationReview
		}
		seenParents := map[string]bool{}
		for index, parent := range parents {
			parentIndex, exists := indices[parent]
			if !exists || seenParents[parent] || (index == 0 && step.PreviousCanvasNodeID != steps[parentIndex].CanvasNodeID) {
				return workflowImageGraph{}, ErrGenerationReview
			}
			seenParents[parent] = true
			graph.Inputs[node.ID] = append(graph.Inputs[node.ID], parent)
		}
		if len(parents) > 0 {
			graph.Parents[node.ID] = parents[0]
		}
		if frozen.OutputIndex < 0 || frozen.OutputIndex > len(steps) || (frozen.OutputIndex > 0 && outputs[frozen.OutputIndex] != "") {
			return workflowImageGraph{}, ErrGenerationReview
		}
		if frozen.OutputIndex > 0 {
			outputs[frozen.OutputIndex] = node.ID
		}
		indices[node.ID], canvasIDs[step.CanvasNodeID] = i, true
		graph.Order = append(graph.Order, node)
	}
	if (version == 3) != (graph.Text != nil) || (graph.Text != nil && canvasIDs[graph.Text.CanvasNodeID]) {
		return workflowImageGraph{}, ErrGenerationReview
	}
	for i := 1; i <= len(outputs); i++ {
		if outputs[i] == "" {
			return workflowImageGraph{}, ErrGenerationReview
		}
		graph.Outputs = append(graph.Outputs, outputs[i])
	}
	edges := make([]cw.Edge, 0, len(graph.Parents))
	for _, node := range graph.Order {
		for index, parent := range graph.Inputs[node.ID] {
			edges = append(edges, cw.Edge{From: parent, To: node.ID, FromPort: "output", ToPort: "referenceImages", Order: index})
		}
	}
	nodes := append([]cw.Node{}, graph.Order...)
	if graph.Text != nil {
		nodes = append(nodes, graph.Text.Node)
		edges = append(edges, cw.Edge{From: graph.Text.Node.ID, To: graph.Text.Target, FromPort: "output", ToPort: "prompt"})
		for _, node := range graph.Order {
			if node.ID == graph.Text.Target {
				if _, err := workflowGraphPrompt(graph, node); err != nil {
					return workflowImageGraph{}, ErrGenerationReview
				}
			}
		}
	}
	checked, err := teamWorkflowImageGraph(cw.Definition{Version: 1, Nodes: nodes, Edges: edges, OutputNodeIDs: graph.Outputs})
	if checked.Text != nil && graph.Text != nil {
		checked.Text.CanvasNodeID, checked.Text.Value = graph.Text.CanvasNodeID, graph.Text.Value
	}
	if err != nil || !reflect.DeepEqual(checked, graph) {
		return workflowImageGraph{}, ErrGenerationReview
	}
	return graph, nil
}

package team

import (
	"bytes"
	"encoding/json"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/canvas/capability"
	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

func (s *AssistantCanvas) executeGraphInTx(tx *gorm.DB, service *canvas.Service, member model.TeamMember, operation string, params json.RawMessage) (json.RawMessage, error) {
	var args struct {
		CanvasID         string `json:"canvasId"`
		ExpectedRevision *int64 `json:"expectedRevision"`
		Nodes            []struct {
			Title  string `json:"title"`
			Type   string `json:"type"`
			Prompt string `json:"prompt"`
		} `json:"nodes"`
		NodeID     string `json:"nodeId"`
		FromNodeID string `json:"fromNodeId"`
		ToNodeID   string `json:"toNodeId"`
	}
	if err := decodeTeamAssistantParams(params, &args); err != nil {
		return nil, err
	}
	if args.CanvasID != s.canvasID || args.ExpectedRevision == nil || *args.ExpectedRevision <= 0 {
		return nil, ErrInvalid
	}
	raw, err := service.UserCanvasProject(member.TeamID, s.canvasID)
	if err != nil {
		return nil, err
	}
	var doc map[string]any
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := decoder.Decode(&doc); err != nil || doc == nil {
		return nil, ErrInvalid
	}
	nodes, ok := doc["nodes"].([]any)
	if !ok {
		return nil, ErrInvalid
	}
	connections, ok := doc["connections"].([]any)
	if !ok {
		return nil, ErrInvalid
	}
	result := map[string]any{"canvasId": s.canvasID}
	switch operation {
	case "canvas.nodes.create":
		if len(args.Nodes) == 0 || len(args.Nodes) > 8 || args.NodeID != "" || args.FromNodeID != "" || args.ToNodeID != "" {
			return nil, ErrInvalid
		}
		drafts := make([]canvas.NodeDraft, 0, len(args.Nodes))
		for _, node := range args.Nodes {
			drafts = append(drafts, canvas.NodeDraft{Title: node.Title, Type: node.Type, Prompt: node.Prompt})
		}
		created, err := canvas.CreateTeamAssistantNodes(doc, drafts)
		if err != nil {
			return nil, err
		}
		result["created"] = created
	case "canvas.node.delete":
		if !validAssistantOperationID(args.NodeID, 80) || len(args.Nodes) != 0 || args.FromNodeID != "" || args.ToNodeID != "" {
			return nil, ErrInvalid
		}
		node, err := teamAssistantNode(doc, args.NodeID)
		if err != nil {
			return nil, err
		}
		if err := protectTeamAssistantDeletion(tx, member.TeamID, s.canvasID, args.NodeID, node); err != nil {
			return nil, err
		}
		kept := make([]any, 0, len(nodes)-1)
		for _, item := range nodes {
			node, _ := item.(map[string]any)
			id, _ := node["id"].(string)
			parent, _ := node["parentId"].(string)
			if parent == args.NodeID && id != args.NodeID {
				return nil, operations.Conflict("node_has_children", "不能删除包含其他节点的容器", nil)
			}
			if id != args.NodeID {
				kept = append(kept, item)
			}
		}
		doc["nodes"] = kept
		remaining := make([]any, 0, len(connections))
		removed := []string{}
		for _, item := range connections {
			edge, _ := item.(map[string]any)
			from, _ := edge["fromNodeId"].(string)
			to, _ := edge["toNodeId"].(string)
			if from == args.NodeID || to == args.NodeID {
				id, _ := edge["id"].(string)
				removed = append(removed, id)
			} else {
				remaining = append(remaining, item)
			}
		}
		doc["connections"] = remaining
		result["deletedNodeIds"] = []string{args.NodeID}
		result["deletedEdgeIds"] = removed
	case "canvas.edge.create":
		if !validAssistantOperationID(args.FromNodeID, 80) || !validAssistantOperationID(args.ToNodeID, 80) || args.FromNodeID == args.ToNodeID || args.NodeID != "" || len(args.Nodes) != 0 {
			return nil, ErrInvalid
		}
		from, err := teamAssistantNode(doc, args.FromNodeID)
		if err != nil {
			return nil, err
		}
		to, err := teamAssistantNode(doc, args.ToNodeID)
		if err != nil {
			return nil, err
		}
		fromType, _ := from["type"].(string)
		toType, _ := to["type"].(string)
		registry := capability.BuiltinRegistry()
		if err := registry.ValidateReferenceConnection(fromType, toType); err != nil {
			return nil, kernel.NewAppError(http.StatusBadRequest, err.Error())
		}
		inputs := map[string]bool{}
		for _, item := range connections {
			edge, _ := item.(map[string]any)
			fromID, _ := edge["fromNodeId"].(string)
			toID, _ := edge["toNodeId"].(string)
			if fromID == args.FromNodeID && toID == args.ToNodeID {
				revision, ok := doc["revision"].(json.Number)
				current, revErr := revision.Int64()
				if !ok || revErr != nil || current != *args.ExpectedRevision {
					return nil, kernel.NewAppError(http.StatusConflict, "画布已更新，请重新读取后再连接")
				}
				id, _ := edge["id"].(string)
				result["edgeId"], result["created"], result["revision"] = id, false, current
				var output json.RawMessage
				if err := marshalTeamAssistantResult(&output, result); err != nil {
					return nil, err
				}
				return output, nil
			}
			if toID == args.ToNodeID {
				inputs[fromID] = true
			}
		}
		inputs[args.FromNodeID] = true
		if limit := registry.MaxReferenceInputCount(toType); limit > 0 && len(inputs) > limit {
			return nil, kernel.NewAppError(http.StatusBadRequest, "目标节点输入数量已达上限")
		}
		if assistantConnectionCreatesCycle(connections, args.FromNodeID, args.ToNodeID) {
			return nil, operations.InvalidArg("cycle", "连线不能形成循环")
		}
		edgeID := "edge-" + kernel.NewID()
		doc["connections"] = append(connections, map[string]any{"id": edgeID, "fromNodeId": args.FromNodeID, "toNodeId": args.ToNodeID})
		result["edgeId"], result["created"] = edgeID, true
	default:
		return nil, ErrForbidden
	}
	nextNodes, err := json.Marshal(doc["nodes"])
	if err != nil {
		return nil, err
	}
	if err := protectGenerationNodes(tx, service, member.TeamID, s.canvasID, nextNodes); err != nil {
		return nil, err
	}
	nextConnections, err := json.Marshal(doc["connections"])
	if err != nil {
		return nil, err
	}
	overlay, err := json.Marshal(map[string]json.RawMessage{"nodes": nextNodes, "connections": nextConnections})
	if err != nil {
		return nil, err
	}
	summary, _, err := service.CommitUserCanvasDocument(member.TeamID, s.canvasID, *args.ExpectedRevision, overlay)
	if err != nil {
		return nil, err
	}
	result["revision"] = summary.Revision
	var output json.RawMessage
	if err := marshalTeamAssistantResult(&output, result); err != nil {
		return nil, err
	}
	return output, nil
}

func protectTeamAssistantDeletion(tx *gorm.DB, teamID, canvasID, nodeID string, node map[string]any) error {
	active := []model.TaskStatus{model.TaskStatusQueued, model.TaskStatusRunning}
	var count int64
	if err := tx.Table("dxtv_team_generation_charges AS charges").
		Joins("LEFT JOIN tasks ON tasks.id = charges.task_id AND tasks.user_id = charges.team_id").
		Where("charges.team_id = ? AND charges.canvas_id = ? AND charges.node_id = ? AND (charges.status = ? OR tasks.status IN ?)", teamID, canvasID, nodeID, "reserved", active).
		Count(&count).Error; err != nil {
		return err
	}
	if count == 0 {
		metadata, _ := node["metadata"].(map[string]any)
		taskID, _ := metadata["taskId"].(string)
		if taskID != "" {
			if err := tx.Model(&model.Task{}).Where("id = ? AND user_id = ? AND status IN ?", taskID, teamID, active).Count(&count).Error; err != nil {
				return err
			}
		}
	}
	if count != 0 {
		return kernel.NewAppError(http.StatusConflict, "生成节点仍在处理或积分核对中，暂不能删除")
	}
	return nil
}

func assistantConnectionCreatesCycle(connections []any, from, to string) bool {
	adjacent := map[string][]string{}
	for _, item := range connections {
		edge, _ := item.(map[string]any)
		source, _ := edge["fromNodeId"].(string)
		target, _ := edge["toNodeId"].(string)
		if strings.TrimSpace(source) != "" && strings.TrimSpace(target) != "" {
			adjacent[source] = append(adjacent[source], target)
		}
	}
	pending := []string{to}
	visited := map[string]bool{}
	for len(pending) > 0 {
		current := pending[len(pending)-1]
		pending = pending[:len(pending)-1]
		if current == from {
			return true
		}
		if visited[current] {
			continue
		}
		visited[current] = true
		pending = append(pending, adjacent[current]...)
	}
	return false
}

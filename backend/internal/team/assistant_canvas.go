package team

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"io"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

type AssistantCanvas struct {
	workspace  *CanvasWorkspace
	turnID     string
	teamID     string
	memberID   string
	canvasID   string
	permission string
}

type teamAssistantDescriptorScope struct{}

func (teamAssistantDescriptorScope) Visible(op *operations.Op) bool {
	if op == nil || op.SubmitsGeneration || op.ReplayUnsafe || op.ExternalOnly || !op.AssistantVisible("canvas") {
		return false
	}
	switch op.ID {
	case "canvas.get", "asset.get":
		return op.ReadOnly
	case "canvas.node.update", "canvas.nodes.create", "canvas.node.delete", "canvas.edge.create":
		return !op.ReadOnly && op.Scope == operations.ScopeCanvas
	default:
		return false
	}
}

func (teamAssistantDescriptorScope) Allows(*operations.Op, json.RawMessage) error {
	return operations.PermissionDenied("team_adapter_required", "团队助手必须通过团队画布适配器执行")
}

func teamAssistantDescriptors(readOnly bool) []operations.Descriptor {
	registry := operations.NewRegistry(nil, nil)
	operations.RegisterDefaultOps(registry)
	descriptors := registry.List(operations.AssistantCaller(teamAssistantDescriptorScope{}, readOnly))
	for i := range descriptors {
		descriptors[i].AssistantModes = []string{"canvas"}
		if descriptors[i].ReadOnly {
			descriptors[i].AssistantModes = append(descriptors[i].AssistantModes, "read-only")
		}
		switch descriptors[i].ID {
		case "asset.get":
			descriptors[i].Scope = operations.ScopeCanvas
			descriptors[i].Summary = "读取当前团队画布或本轮指定的团队素材"
		case "canvas.node.update", "canvas.nodes.create", "canvas.node.delete", "canvas.edge.create":
			descriptors[i].Replay = "safe"
		}
	}
	return descriptors
}

func (s *CanvasWorkspace) AssistantDescriptors(ctx context.Context, token, canvasID string) ([]operations.Descriptor, string, error) {
	if s == nil || s.db == nil || s.canvas == nil || ctx == nil || canvasID == "" || canvasID != strings.TrimSpace(canvasID) {
		return nil, "", ErrInvalid
	}
	workspace := *s
	workspace.db = s.db.WithContext(ctx)
	var descriptors []operations.Descriptor
	var permission string
	err := workspace.scopedDB(token, false, func(tx *gorm.DB, member model.TeamMember) error {
		if _, err := s.canvas.WithRepository(repository.New(tx)).UserCanvasProject(member.TeamID, canvasID); err != nil {
			return err
		}
		permission = AssistantEdit
		if member.Role == RoleViewer {
			permission = AssistantRead
		}
		descriptors = teamAssistantDescriptors(permission == AssistantRead)
		return nil
	})
	return descriptors, permission, err
}

func (s *AssistantCanvas) Descriptors(ctx context.Context, token string) ([]operations.Descriptor, error) {
	var descriptors []operations.Descriptor
	err := s.scoped(ctx, token, false, func(_ *gorm.DB, service *canvas.Service, member model.TeamMember) error {
		if _, err := service.UserCanvasProject(member.TeamID, s.canvasID); err != nil {
			return err
		}
		descriptors = teamAssistantDescriptors(member.Role == RoleViewer || s.permission == AssistantRead)
		return nil
	})
	return descriptors, err
}

func (s *AssistantCanvas) Execute(ctx context.Context, token, operation string, params json.RawMessage) (json.RawMessage, error) {
	if assistantWriteOperation(operation) {
		return nil, operations.InvalidArg("operation_id_required", "写操作必须通过持久回执执行")
	}
	if operation != "canvas.get" && operation != "asset.get" {
		return nil, operations.PermissionDenied("team_operation_denied", "团队助手暂不支持此操作")
	}
	if len(params) == 0 || len(params) > 1<<20 {
		return nil, operations.InvalidArg("invalid_params", "操作参数无效")
	}
	var result json.RawMessage
	err := s.scoped(ctx, token, false, func(tx *gorm.DB, service *canvas.Service, member model.TeamMember) error {
		var err error
		result, err = s.executeInTx(tx, service, member, operation, params)
		return err
	})
	return result, err
}

func (s *AssistantCanvas) executeInTx(tx *gorm.DB, service *canvas.Service, member model.TeamMember, operation string, params json.RawMessage) (json.RawMessage, error) {
	var result json.RawMessage
	err := func() error {
		switch operation {
		case "canvas.get":
			var args struct {
				CanvasID string `json:"canvasId"`
			}
			if err := decodeTeamAssistantParams(params, &args); err != nil {
				return err
			}
			if args.CanvasID != s.canvasID {
				return operations.PermissionDenied("team_canvas_scope_denied", "只能读取当前团队画布")
			}
			document, err := service.UserCanvasProject(member.TeamID, s.canvasID)
			if err != nil {
				return err
			}
			return marshalTeamAssistantResult(&result, map[string]any{"canvasId": s.canvasID, "canvas": json.RawMessage(document)})
		case "asset.get":
			var args struct {
				AssetID string `json:"assetId"`
			}
			if err := decodeTeamAssistantParams(params, &args); err != nil {
				return err
			}
			if args.AssetID == "" || strings.TrimSpace(args.AssetID) != args.AssetID {
				return ErrInvalid
			}
			document, err := service.UserCanvasProject(member.TeamID, s.canvasID)
			if err != nil {
				return err
			}
			if !teamAssistantCanvasReferencesAsset(document, args.AssetID) {
				allowed, err := assistantInputAllowsAsset(tx, s.turnID, args.AssetID)
				if err != nil {
					return err
				}
				if !allowed {
					return operations.PermissionDenied("team_asset_scope_denied", "只能读取当前画布或本轮指定的团队素材")
				}
			}
			asset, err := service.UserAsset(member.TeamID, args.AssetID)
			if err != nil {
				return err
			}
			asset, err = teamAssetDocument(asset)
			if err != nil {
				return err
			}
			return marshalTeamAssistantResult(&result, map[string]any{"assetId": args.AssetID, "asset": json.RawMessage(asset)})
		case "canvas.nodes.create", "canvas.node.delete", "canvas.edge.create":
			var err error
			result, err = s.executeGraphInTx(tx, service, member, operation, params)
			return err
		case "canvas.node.update":
			var args struct {
				CanvasID         string `json:"canvasId"`
				NodeID           string `json:"nodeId"`
				ExpectedRevision *int64 `json:"expectedRevision"`
				Patch            struct {
					Title   *string `json:"title"`
					Prompt  *string `json:"prompt"`
					Content *string `json:"content"`
				} `json:"patch"`
			}
			if err := decodeTeamAssistantParams(params, &args); err != nil {
				return err
			}
			if args.CanvasID != s.canvasID {
				return operations.PermissionDenied("team_canvas_scope_denied", "只能修改当前团队画布")
			}
			if args.NodeID == "" || strings.TrimSpace(args.NodeID) != args.NodeID || args.ExpectedRevision == nil || *args.ExpectedRevision <= 0 {
				return ErrInvalid
			}
			patch := map[string]any{}
			if args.Patch.Title != nil {
				patch["title"] = *args.Patch.Title
			}
			if args.Patch.Prompt != nil {
				patch["prompt"] = *args.Patch.Prompt
			}
			if args.Patch.Content != nil {
				patch["content"] = *args.Patch.Content
			}
			if len(patch) == 0 {
				return ErrInvalid
			}
			document, err := service.UserCanvasProject(member.TeamID, s.canvasID)
			if err != nil {
				return err
			}
			var doc map[string]any
			decoder := json.NewDecoder(bytes.NewReader(document))
			decoder.UseNumber()
			if err := decoder.Decode(&doc); err != nil || doc == nil {
				return ErrInvalid
			}
			if _, err := teamAssistantNode(doc, args.NodeID); err != nil {
				return err
			}
			if err := canvas.ApplyCanvasNodeFieldsPatch(doc, args.NodeID, patch); err != nil {
				return err
			}
			nodes, err := json.Marshal(doc["nodes"])
			if err != nil {
				return err
			}
			if err := protectGenerationNodes(tx, service, member.TeamID, s.canvasID, nodes); err != nil {
				return err
			}
			overlay, err := json.Marshal(map[string]json.RawMessage{"nodes": nodes})
			if err != nil {
				return err
			}
			summary, saved, err := service.CommitUserCanvasDocument(member.TeamID, s.canvasID, *args.ExpectedRevision, overlay)
			if err != nil {
				return err
			}
			var savedDoc map[string]any
			savedDecoder := json.NewDecoder(bytes.NewReader(saved))
			savedDecoder.UseNumber()
			if err := savedDecoder.Decode(&savedDoc); err != nil {
				return err
			}
			node, err := teamAssistantNode(savedDoc, args.NodeID)
			if err != nil {
				return err
			}
			return marshalTeamAssistantResult(&result, map[string]any{"canvasId": s.canvasID, "nodeId": args.NodeID, "node": node, "revision": summary.Revision})
		}
		return ErrForbidden
	}()
	return result, err
}

func decodeTeamAssistantParams(raw json.RawMessage, target any) error {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(target); err != nil {
		return operations.InvalidArg("invalid_params", "操作参数无效")
	}
	if err := decoder.Decode(new(json.RawMessage)); !errors.Is(err, io.EOF) {
		return operations.InvalidArg("invalid_params", "操作参数包含多余内容")
	}
	return nil
}

func marshalTeamAssistantResult(result *json.RawMessage, value any) error {
	raw, err := json.Marshal(value)
	if err != nil {
		return err
	}
	*result, err = operations.SanitizeTeamAssistantDocument(raw)
	return err
}

func teamAssistantNode(doc map[string]any, id string) (map[string]any, error) {
	nodes, ok := doc["nodes"].([]any)
	if !ok {
		return nil, ErrInvalid
	}
	var found map[string]any
	for _, item := range nodes {
		node, ok := item.(map[string]any)
		if !ok {
			continue
		}
		nodeID, ok := node["id"].(string)
		if !ok || nodeID != id {
			continue
		}
		if found != nil {
			return nil, ErrInvalid
		}
		found = node
	}
	if found == nil {
		return nil, operations.NotFound("node_not_found", "当前画布中没有该节点")
	}
	return found, nil
}

func teamAssistantCanvasReferencesAsset(document json.RawMessage, assetID string) bool {
	var doc struct {
		Nodes []struct {
			Metadata struct {
				AssetID          string `json:"assetId"`
				CharacterAssetID string `json:"characterAssetId"`
				Storyboard       struct {
					Rows []struct {
						Characters []struct {
							CharacterAssetID string `json:"characterAssetId"`
						} `json:"characters"`
					} `json:"rows"`
				} `json:"storyboard"`
			} `json:"metadata"`
		} `json:"nodes"`
	}
	if json.Unmarshal(document, &doc) != nil {
		return false
	}
	for _, node := range doc.Nodes {
		if node.Metadata.AssetID == assetID || node.Metadata.CharacterAssetID == assetID {
			return true
		}
		for _, row := range node.Metadata.Storyboard.Rows {
			for _, character := range row.Characters {
				if character.CharacterAssetID == assetID {
					return true
				}
			}
		}
	}
	return false
}

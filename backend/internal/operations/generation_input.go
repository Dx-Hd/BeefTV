package operations

import (
	"fmt"
	"strings"

	"infinite-canvas/backend/internal/model"
)

func BuildGenerationTaskInput(userID string, target GenerationTarget, nodes map[string]map[string]any, config map[string]any, readResource func(string) (*model.Resource, error)) (map[string]any, error) {
	input := map[string]any{"mode": target.Kind, "prompt": target.Prompt, "config": config, "metadata": map[string]any{"nodeId": target.NodeID, "sourceNodeId": target.NodeID, "outputNodeIds": []string{target.NodeID}, "source": "assistant-production"}}
	if target.TeamSkillContext != nil {
		input["teamSkillContext"] = target.TeamSkillContext
	}
	for key, value := range target.Metadata {
		input["metadata"].(map[string]any)[key] = value
	}
	for _, key := range []string{"videoStartFrameNodeId", "videoEndFrameNodeId", "videoMiddleFrameNodeId"} {
		if value := target.Parameters[key]; value != "" {
			input["metadata"].(map[string]any)[key] = value
		}
	}
	var firstImage *model.Resource
	appendReference := func(media map[string]any, resource *model.Resource) {
		field := map[string]string{"image": "referenceImages", "video": "referenceVideos", "audio": "referenceAudios"}[resource.Kind]
		list, _ := input[field].([]any)
		input[field] = append(list, media)
		if resource.Kind == "image" && firstImage == nil {
			firstImage = resource
		}
	}
	if frozen := target.TeamCharacterContext; frozen != nil {
		input["teamCharacterContext"] = frozen
		for _, slot := range frozen.References {
			media, resource, err := generationStoredMedia(userID, slot.NodeID, slot.Kind, slot.StorageKey, readResource)
			if err != nil {
				return nil, err
			}
			if resource.Size != slot.Bytes || resource.MimeType != slot.MIME {
				return nil, PreconditionFailed("generation_dependencies_not_ready", "已确认的角色参考素材已变化", nil)
			}
			appendReference(media, resource)
		}
	} else {
		for _, id := range target.ReferenceNodeIDs {
			media, resource, err := generationNodeMedia(userID, id, nodes, readResource, target.ResolvedReferenceKeys[id])
			if err != nil {
				return nil, err
			}
			appendReference(media, resource)
		}
	}
	if target.MaskNodeID != "" {
		if target.Kind != "image" || firstImage == nil || target.MaskNodeID == target.NodeID {
			return nil, InvalidArg("invalid_generation_mask", "蒙版编辑必须选择一张已保存的源图片和 PNG 蒙版")
		}
		mask, resource, err := generationNodeMedia(userID, target.MaskNodeID, nodes, readResource, "")
		if err != nil {
			return nil, err
		}
		if resource.Kind != "image" || !strings.EqualFold(resource.MimeType, "image/png") {
			return nil, InvalidArg("invalid_generation_mask", "蒙版必须是团队内已保存的 PNG 图片")
		}
		if firstImage.Width > 0 && firstImage.Height > 0 && resource.Width > 0 && resource.Height > 0 && (firstImage.Width != resource.Width || firstImage.Height != resource.Height) {
			return nil, InvalidArg("invalid_generation_mask", "蒙版尺寸必须与第一张源图片一致")
		}
		input["mask"] = mask
	}
	return input, nil
}

func generationNodeMedia(userID, id string, nodes map[string]map[string]any, readResource func(string) (*model.Resource, error), resolvedKey string) (map[string]any, *model.Resource, error) {
	node := nodes[id]
	meta, _ := node["metadata"].(map[string]any)
	if meta["status"] == "loading" || meta["taskStatus"] == "queued" || meta["taskStatus"] == "running" || meta["generationSubmissionState"] == "submitting" {
		return nil, nil, PreconditionFailed("generation_dependencies_not_ready", "参考素材仍在生成，请等待原任务保存", nil)
	}
	key, _ := meta["storageKey"].(string)
	kind := fmt.Sprint(node["type"])
	if resolvedKey != "" {
		if kind != "drawing" && kind != "media-conversion" {
			return nil, nil, InvalidArg("unsupported_reference", "无法核对参考素材类型")
		}
		key, kind = resolvedKey, "image"
	}
	return generationStoredMedia(userID, id, kind, key, readResource)
}

func generationStoredMedia(userID, id, kind, key string, readResource func(string) (*model.Resource, error)) (map[string]any, *model.Resource, error) {
	if !strings.HasPrefix(key, "resource:") || strings.TrimPrefix(key, "resource:") == "" {
		return nil, nil, PreconditionFailed("generation_dependencies_not_ready", "参考素材尚未保存", nil)
	}
	resource, err := readResource(strings.TrimPrefix(key, "resource:"))
	if err != nil {
		return nil, nil, err
	}
	if resource.UserID != userID || resource.Status != "ready" {
		return nil, nil, PreconditionFailed("generation_dependencies_not_ready", "参考素材尚未就绪或不属于当前工作区", nil)
	}
	if (kind != "image" && kind != "video" && kind != "audio") || resource.Kind != kind {
		return nil, nil, InvalidArg("unsupported_reference", "本次制作只支持已保存的图片、视频和声音参考")
	}
	return map[string]any{"id": id, "storageKey": key, "mimeType": resource.MimeType, "width": resource.Width, "height": resource.Height, "durationMs": resource.DurationMs}, resource, nil
}

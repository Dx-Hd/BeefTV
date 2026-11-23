package team

import (
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/generation"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"
)

var characterMediaMention = regexp.MustCompile(`@\[node:([^\]]+)\]|@(角色|图片|视频|音频|文本|绘图)\s*([0-9]+)`)

// prepareCharacterMediaPlan uses saved edges for mention numbering and then
// renders the selected nodes against the order in which their media is emitted.
func prepareCharacterMediaPlan(resources *characterMediaResources, canvasID string, document map[string]any, target operations.GenerationTarget, special map[string]string, includeVoice bool, imageCapacity ...int) (*model.TeamMediaCharacterContext, error) {
	if len(imageCapacity) > 1 || (len(imageCapacity) == 1 && imageCapacity[0] < 0) || (includeVoice && target.Kind != "video") {
		return nil, ErrGenerationMode
	}
	if target.Kind == "video" && (target.Parameters["videoStartFrameNodeId"] != "" || target.Parameters["videoEndFrameNodeId"] != "" || target.Parameters["videoMiddleFrameNodeId"] != "") {
		if _, err := inspectTeamVideoAdvancedFrames(document, target); err != nil {
			return nil, err
		}
	}
	nodes := make(map[string]map[string]any)
	for _, raw := range arrayValues(document["nodes"]) {
		node, _ := raw.(map[string]any)
		id := storyboardString(node["id"])
		if id == "" || nodes[id] != nil {
			return nil, ErrGenerationMode
		}
		nodes[id] = node
	}
	wanted := make(map[string]bool, len(target.ReferenceNodeIDs))
	for _, id := range target.ReferenceNodeIDs {
		wanted[id] = true
	}
	var order []string
	var selections []characterMediaSelection
	byNode := make(map[string]characterMediaSelection)
	sourceLabels := make(map[string][]string)
	seen := make(map[string]bool)
	for _, raw := range arrayValues(document["connections"]) {
		edge, _ := raw.(map[string]any)
		if edge["toNodeId"] != target.NodeID {
			continue
		}
		id := storyboardString(edge["fromNodeId"])
		node := nodes[id]
		if seen[id] || node == nil || id == target.NodeID {
			return nil, ErrGenerationMode
		}
		seen[id] = true
		meta, _ := node["metadata"].(map[string]any)
		kind := storyboardString(node["type"])
		label := map[string]string{"image": "图片", "video": "视频", "audio": "音频", "drawing": "绘图", "media-conversion": "图片"}[kind]
		if meta["workflowKind"] == "character" {
			label = "角色"
		} else if special[id] == "" && storyboardString(meta["storageKey"]) == "" && storyboardString(meta["content"]) == "" && (kind != "drawing" || storyboardString(meta["drawingId"]) == "") {
			label = ""
		}
		if label != "" {
			sourceLabels[label] = append(sourceLabels[label], id)
		}
		if !wanted[id] {
			continue
		}
		delete(wanted, id)
		order = append(order, id)
		if label != "角色" {
			continue
		}
		selection, err := resolveCharacterMedia(resources, canvasID, id, meta, 1, includeVoice)
		if err != nil {
			return nil, err
		}
		byNode[id] = selection
		selections = append(selections, selection)
	}
	if len(wanted) != 0 || len(selections) == 0 || len(selections) > 16 {
		return nil, ErrGenerationMode
	}
	imageCount := len(selections)
	for _, id := range order {
		if _, character := byNode[id]; !character && (nodes[id]["type"] == "image" || special[id] != "") {
			imageCount++
		}
	}
	if target.Kind == "video" {
		var primary []model.TeamMediaCharacterReference
		for _, id := range order {
			meta, _ := nodes[id]["metadata"].(map[string]any)
			kind, key := storyboardString(nodes[id]["type"]), storyboardString(meta["storageKey"])
			if selection, ok := byNode[id]; ok {
				kind, key = "image", selection.Images[0].StorageKey
			} else if special[id] != "" {
				kind, key = "image", special[id]
			}
			primary = append(primary, model.TeamMediaCharacterReference{TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: id, Kind: kind, StorageKey: key}})
		}
		frames, _, err := characterVideoReferencePlan(characterVideoMetadata(target), primary)
		if err != nil {
			return nil, err
		}
		imageCount = teamVideoFrameCounts(frames)[0]
	}
	remainingImages := 0
	if len(imageCapacity) == 1 {
		limit := imageCapacity[0]
		if limit > 16 {
			limit = 16
		}
		if imageCount > limit {
			return nil, ErrGenerationMode
		}
		remainingImages = limit - imageCount
	}
	usedImages := make(map[string]bool, len(selections))
	for _, selection := range selections {
		usedImages[selection.Images[0].StorageKey] = true
	}
	for i := range selections {
		selection := &selections[i]
		metadata, _ := nodes[selection.NodeID]["metadata"].(map[string]any)
		for count := 2; remainingImages > 0 && count <= 16; count++ {
			expanded, err := resolveCharacterMedia(resources, canvasID, selection.NodeID, metadata, count, false)
			if err != nil {
				return nil, err
			}
			if len(expanded.Images) < count {
				break
			}
			item := expanded.Images[count-1]
			if !usedImages[item.StorageKey] {
				selection.Images = append(selection.Images, item)
				usedImages[item.StorageKey] = true
				remainingImages--
			}
		}
		byNode[selection.NodeID] = *selection
	}
	if target.Metadata["videoReferenceOrder"] != nil {
		var stored []string
		switch values := target.Metadata["videoReferenceOrder"].(type) {
		case []string:
			stored = values
		case []any:
			for _, raw := range values {
				id, ok := raw.(string)
				if !ok {
					return nil, ErrGenerationMode
				}
				stored = append(stored, id)
			}
		default:
			return nil, ErrGenerationMode
		}
		remaining := make(map[string]bool, len(order))
		for _, id := range order {
			remaining[id] = true
		}
		for _, id := range stored {
			if !remaining[id] {
				return nil, ErrGenerationMode
			}
			delete(remaining, id)
		}
	}
	// Build a stable base before applying any explicit mixed-media order.
	sorted := make([]string, 0, len(order))
	for _, id := range order {
		if _, character := byNode[id]; !character {
			sorted = append(sorted, id)
		}
	}
	for _, id := range order {
		if _, character := byNode[id]; character {
			sorted = append(sorted, id)
		}
	}
	order = sorted
	grouped := map[string][]model.TeamMediaCharacterReference{}
	supplementSlots := map[string][]string{}
	voiceSlots := map[string]string{}
	audioKeys := map[string]string{}
	usedSlots := map[string]bool{}
	appendSlot := func(id, kind string, item characterMediaItem) {
		grouped[kind] = append(grouped[kind], model.TeamMediaCharacterReference{
			TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: id, Kind: kind, StorageKey: item.StorageKey},
			SHA256:                       item.Content.SHA256, Bytes: item.Content.Bytes, MIME: item.Content.MIME,
		})
	}
	for _, id := range order {
		if selection, ok := byNode[id]; ok {
			appendSlot(id, "image", selection.Images[0])
			continue
		}
		node := nodes[id]
		meta, _ := node["metadata"].(map[string]any)
		if !generationSpecialReferenceReady(meta) {
			return nil, ErrGenerationMode
		}
		kind, key := storyboardString(node["type"]), storyboardString(meta["storageKey"])
		if special[id] != "" {
			kind, key = "image", special[id]
		}
		if !strings.HasPrefix(key, "resource:") || (kind != "image" && (target.Kind != "video" || (kind != "video" && kind != "audio"))) {
			return nil, ErrGenerationMode
		}
		item, err := resources.item(strings.TrimPrefix(key, "resource:"), kind, "reference", id)
		if err != nil {
			return nil, err
		}
		appendSlot(id, kind, item)
		if kind == "audio" && audioKeys[key] == "" {
			audioKeys[key] = id
		}
	}
	for _, selection := range selections {
		for _, item := range selection.Images[1:] {
			slotID, err := storyboardDigest([]string{"character-image", selection.NodeID, item.BindingID, item.StorageKey})
			if err != nil || nodes[slotID] != nil || usedSlots[slotID] {
				return nil, ErrGenerationMode
			}
			usedSlots[slotID] = true
			appendSlot(slotID, "image", item)
			supplementSlots[selection.NodeID] = append(supplementSlots[selection.NodeID], slotID)
		}
	}
	for _, id := range order {
		selection := byNode[id]
		if selection.Voice == nil {
			continue
		}
		key := selection.Voice.StorageKey
		if audioKeys[key] == "" {
			slotID, err := storyboardDigest([]string{"character-voice", id})
			if err != nil || nodes[slotID] != nil || usedSlots[slotID] {
				return nil, ErrGenerationMode
			}
			usedSlots[slotID] = true
			appendSlot(slotID, "audio", *selection.Voice)
			audioKeys[key] = slotID
		}
		voiceSlots[id] = audioKeys[key]
	}
	var refs []model.TeamMediaCharacterReference
	var err error
	for _, kind := range []string{"image", "video", "audio"} {
		if len(grouped[kind]) > 16 {
			return nil, ErrGenerationMode
		}
		refs = append(refs, grouped[kind]...)
	}
	var framePlan generation.TeamVideoFramePlan
	if target.Kind == "video" {
		framePlan, refs, err = characterVideoReferencePlan(characterVideoMetadata(target), refs)
		if err != nil {
			return nil, err
		}
	} else {
		for _, ref := range refs {
			framePlan.References = append(framePlan.References, generation.TeamVideoFrameItem{NodeID: ref.NodeID, Kind: ref.Kind})
		}
	}
	labels := make(map[string]string, len(refs))
	counts := map[string]int{}
	for _, ref := range framePlan.References {
		counts[ref.Kind]++
		if labels[ref.NodeID] == "" {
			labels[ref.NodeID] = fmt.Sprintf("@%s%d", map[string]string{"image": "图片", "video": "视频", "audio": "音频"}[ref.Kind], counts[ref.Kind])
		}
	}
	supplementLabels := make(map[string][]string, len(supplementSlots))
	for id, slots := range supplementSlots {
		for _, slot := range slots {
			supplementLabels[id] = append(supplementLabels[id], labels[slot])
		}
	}
	voiceLabels := make(map[string]string, len(voiceSlots))
	for id, slot := range voiceSlots {
		voiceLabels[id] = labels[slot]
	}
	prompt, err := renderCharacterMediaPrompt(target.Prompt, sourceLabels, labels, supplementLabels, voiceLabels, selections)
	if err != nil {
		return nil, err
	}
	hashInput := []any{"character-media-v1", target.Kind, target.ModelKey, canvasID, target.Prompt, prompt, refs, selections}
	if target.Kind == "video" && target.Metadata["videoEditOperation"] == "reference_to_video" {
		// Preserve the explicitly priced operation even when its emitted order
		// happens to equal the ordinary reference plan.
		hashInput = append(hashInput, target.Metadata["videoEditOperation"], target.Metadata["videoReferenceOrder"])
	}
	if target.Kind == "video" && framePlan.FrameRoles != "" {
		hashInput = append(hashInput, "character-frames-v1", framePlan, characterVideoMetadata(target), target.Parameters["seconds"])
	}
	quoteHash, err := storyboardDigest(hashInput)
	if err != nil {
		return nil, err
	}
	result := &model.TeamMediaCharacterContext{SourcePrompt: target.Prompt, EffectivePrompt: prompt, References: refs, QuoteHash: quoteHash, IncludeVoice: includeVoice}
	if len(imageCapacity) == 1 {
		limit := imageCapacity[0]
		result.ImageCapacity = &limit
	}
	for _, selection := range selections {
		result.CharacterNodes = append(result.CharacterNodes, selection.NodeID)
	}
	return result, nil
}

func renderCharacterMediaPrompt(source string, sourceLabels map[string][]string, labels map[string]string, supplements map[string][]string, voices map[string]string, selections []characterMediaSelection) (string, error) {
	if strings.Contains(source, "@[asset:") || strings.Contains(source, "@[skill:") || strings.Contains(source, "@技能") {
		return "", ErrGenerationMode
	}
	sourceTokens := make(map[string]string)
	for kind, ids := range sourceLabels {
		for i, id := range ids {
			sourceTokens[id] = fmt.Sprintf("@%s%d", kind, i+1)
		}
	}
	invalid := false
	var rendered strings.Builder
	last := 0
	for _, match := range characterMediaMention.FindAllStringSubmatchIndex(source, -1) {
		start, end := match[0], match[1]
		rendered.WriteString(source[last:start])
		token := source[start:end]
		id := ""
		if match[2] >= 0 {
			id = source[match[2]:match[3]]
		}
		boundary := true
		if end < len(source) {
			next, _ := utf8.DecodeRuneInString(source[end:])
			boundary = operations.HasGenerationReferenceMention("@图片1" + string(next))
		}
		if !boundary {
			if id != "" {
				if normalized := sourceTokens[id]; normalized != "" {
					token = normalized
				} else {
					invalid = true
				}
			}
			rendered.WriteString(token)
			last = end
			continue
		}
		if id == "" {
			index, err := strconv.Atoi(source[match[6]:match[7]])
			ids := sourceLabels[source[match[4]:match[5]]]
			if err != nil || index < 1 || index > len(ids) {
				invalid = true
			} else {
				id = ids[index-1]
			}
		}
		if label := labels[id]; label != "" {
			rendered.WriteString(label)
		} else {
			invalid = true
			rendered.WriteString(token)
		}
		last = end
	}
	rendered.WriteString(source[last:])
	if invalid {
		return "", ErrGenerationMode
	}
	prompt := rendered.String()
	for _, selection := range selections {
		prompt += "\n\n" + labels[selection.NodeID] + " " + selection.Prompt
		if extra := supplements[selection.NodeID]; len(extra) != 0 {
			prompt += "\n同一角色的补充外观参考 " + strings.Join(extra, "、")
		}
		if voice := voices[selection.NodeID]; voice != "" {
			prompt += "\n声音参考 " + voice
		}
	}
	return prompt, nil
}

package team

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"regexp"
	"strconv"
	"strings"
	"unicode"
	"unicode/utf8"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

type textGenerationDocument struct {
	Revision int64 `json:"revision"`
	Nodes    []struct {
		ID       string         `json:"id"`
		Type     string         `json:"type"`
		Metadata map[string]any `json:"metadata"`
	} `json:"nodes"`
	Connections []struct {
		FromNodeID string `json:"fromNodeId"`
		ToNodeID   string `json:"toNodeId"`
	} `json:"connections"`
}

type textGenerationReference struct {
	ID       string `json:"id"`
	Text     string `json:"text"`
	Revision string `json:"revision,omitempty"`
	Version  string `json:"version,omitempty"`
	Kind     string `json:"kind,omitempty"`
}

func (r textGenerationReference) labelKind() string {
	if r.Kind != "" {
		return r.Kind
	}
	return "文本"
}

var textGenerationMention = regexp.MustCompile(`@\[(node|asset):([^\]]+)\]|@(图片|视频|音频|文本|角色|绘图)\s*([0-9]+)`)

func resolveTextGenerationReferences(tx *gorm.DB, domain operations.Domain, member model.TeamMember, doc textGenerationDocument, canvasID, nodeID, prompt string) (string, string, error) {
	if strings.Contains(prompt, "@[skill:") || strings.Contains(prompt, "@技能") {
		return "", "", ErrGenerationMode
	}
	nodes := make(map[string]map[string]any, len(doc.Nodes))
	nodeTypes := make(map[string]string, len(doc.Nodes))
	for _, node := range doc.Nodes {
		if node.ID == "" || nodes[node.ID] != nil {
			return "", "", ErrGenerationMode
		}
		nodeTypes[node.ID] = node.Type
		if node.Metadata != nil && (node.Type == "text" || storyboardString(node.Metadata["workflowKind"]) == "character") {
			nodes[node.ID] = node.Metadata
		} else {
			nodes[node.ID] = map[string]any{"unsupported": true}
		}
	}
	for _, edge := range doc.Connections {
		if edge.FromNodeID == nodeID && nodeTypes[edge.ToNodeID] == "config" {
			for _, input := range doc.Connections {
				if input.ToNodeID == edge.ToNodeID && input.FromNodeID != nodeID {
					return "", "", ErrGenerationMode
				}
			}
		}
	}
	assets := map[string]textGenerationReference{}
	loadAsset := func(id string) (textGenerationReference, error) {
		if ref, ok := assets[id]; ok {
			return ref, nil
		}
		if strings.TrimSpace(id) != id || id == "" || len(id) > 80 {
			return textGenerationReference{}, ErrGenerationMode
		}
		var asset model.Asset
		if err := tx.Where("id = ? AND user_id = ?", id, member.TeamID).First(&asset).Error; err != nil || asset.Kind != "text" || asset.Status == model.AssetVersionStatusArchived {
			return textGenerationReference{}, ErrGenerationMode
		}
		versionFingerprint := ""
		if asset.PrimaryVersionID != "" {
			var version model.AssetVersion
			if err := tx.Where("id = ? AND asset_id = ?", asset.PrimaryVersionID, id).First(&version).Error; err != nil || version.Status == model.AssetVersionStatusArchived {
				return textGenerationReference{}, ErrGenerationMode
			}
			versionRaw, err := json.Marshal(version)
			if err != nil {
				return textGenerationReference{}, err
			}
			versionHash := sha256.Sum256(versionRaw)
			versionFingerprint = hex.EncodeToString(versionHash[:])
		}
		raw, err := domain.UserAsset(member.TeamID, id)
		if err != nil {
			return textGenerationReference{}, ErrGenerationMode
		}
		var document struct {
			ID     string `json:"id"`
			Kind   string `json:"kind"`
			Status string `json:"status"`
			Data   struct {
				Content string `json:"content"`
			} `json:"data"`
		}
		if json.Unmarshal(raw, &document) != nil || document.ID != id || document.Kind != "text" || document.Status == "archived" || document.Data.Content == "" {
			return textGenerationReference{}, ErrGenerationMode
		}
		ref := textGenerationReference{ID: "asset:" + id, Text: document.Data.Content, Revision: assetRevision(raw), Version: versionFingerprint}
		assets[id] = ref
		return ref, nil
	}
	connected := []textGenerationReference{}
	byKind := map[string][]textGenerationReference{}
	byNode := map[string]textGenerationReference{}
	for _, edge := range doc.Connections {
		if edge.ToNodeID != nodeID {
			continue
		}
		meta, ok := nodes[edge.FromNodeID]
		if !ok || meta["unsupported"] != nil || edge.FromNodeID == nodeID || byNode[edge.FromNodeID].ID != "" {
			return "", "", ErrGenerationMode
		}
		ref := textGenerationReference{ID: "node:" + edge.FromNodeID}
		if storyboardString(meta["workflowKind"]) == "character" {
			character, err := resolveCanvasCharacterReference(tx, member.TeamID, canvasID, meta, false)
			if err != nil {
				return "", "", err
			}
			ref.Kind = "角色"
			ref.Text = character.prompt()
			ref.Version, err = character.definitionProof()
			if err != nil {
				return "", "", err
			}
		} else {
			ref.Text, _ = meta["content"].(string)
			if ref.Text == "" {
				ref.Text, _ = meta["prompt"].(string)
			}
			if ref.Text == "" || meta["status"] == "loading" || meta["taskStatus"] == "running" || meta["taskStatus"] == "queued" || meta["generationSubmissionState"] == "submitting" || meta["generationSubmissionState"] == "unknown" {
				return "", "", ErrGenerationMode
			}
			assetID, _ := meta["assetId"].(string)
			if linked, _ := meta["teamGenerationAssetId"].(string); linked != "" && linked != assetID {
				return "", "", ErrGenerationMode
			}
			if assetID != "" {
				asset, err := loadAsset(assetID)
				if err != nil || asset.Text != ref.Text {
					return "", "", ErrGenerationMode
				}
				if revision, _ := meta["teamGenerationAssetRevision"].(string); revision != "" && revision != asset.Revision {
					return "", "", ErrGenerationChanged
				}
				ref.Revision, ref.Version = asset.Revision, asset.Version
			}
		}
		connected = append(connected, ref)
		kind := ref.labelKind()
		byKind[kind] = append(byKind[kind], ref)
		byNode[edge.FromNodeID] = ref
	}
	matches := textGenerationMention.FindAllStringSubmatchIndex(prompt, -1)
	selected := []textGenerationReference{}
	labels := map[string]int{}
	counts := map[string]int{}
	var rendered strings.Builder
	last := 0
	for _, match := range matches {
		start, end := match[0], match[1]
		if match[6] >= 0 && end < len(prompt) {
			next, _ := utf8.DecodeRuneInString(prompt[end:])
			if !unicode.IsSpace(next) && !strings.ContainsRune(",.!?;:，。！？；：、)]}】）`\"'|", next) {
				continue
			}
		}
		var ref textGenerationReference
		if match[2] >= 0 {
			kind, id := prompt[match[2]:match[3]], prompt[match[4]:match[5]]
			if kind == "asset" {
				var err error
				ref, err = loadAsset(id)
				if err != nil {
					return "", "", err
				}
			} else {
				ref = byNode[id]
			}
		} else {
			candidates := byKind[prompt[match[6]:match[7]]]
			index, err := strconv.Atoi(prompt[match[8]:match[9]])
			if err != nil || index < 1 || index > len(candidates) {
				return "", "", ErrGenerationMode
			}
			ref = candidates[index-1]
		}
		if ref.ID == "" {
			return "", "", ErrGenerationMode
		}
		kind := ref.labelKind()
		label, ok := labels[ref.ID]
		if !ok {
			selected = append(selected, ref)
			counts[kind]++
			label = counts[kind]
			labels[ref.ID] = label
		}
		if strings.Contains(prompt[last:start], "@[") {
			return "", "", ErrGenerationMode
		}
		rendered.WriteString(prompt[last:start])
		fmt.Fprintf(&rendered, "【%s%d】", kind, label)
		last = end
	}
	if strings.Contains(prompt[last:], "@[") {
		return "", "", ErrGenerationMode
	}
	if len(selected) > 0 {
		rendered.WriteString(prompt[last:])
		prompt = strings.TrimSpace(rendered.String())
		for _, ref := range selected {
			prompt += fmt.Sprintf("\n\n【%s%d】\n%s", ref.labelKind(), labels[ref.ID], ref.Text)
		}
	} else {
		selected = connected
		for _, ref := range connected {
			prompt += "\n\n" + ref.Text
		}
	}
	if len(selected) == 0 {
		return prompt, "", nil
	}
	raw, err := json.Marshal([]any{member.TeamID, member.ID, nodeID, doc.Revision, prompt, selected})
	if err != nil {
		return "", "", err
	}
	digest := sha256.Sum256(raw)
	return prompt, hex.EncodeToString(digest[:]), nil
}

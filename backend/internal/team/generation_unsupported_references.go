package team

import (
	"regexp"
	"strings"

	"infinite-canvas/backend/internal/operations"
)

var unsupportedTeamGenerationMention = regexp.MustCompile(`@(?:角色|技能)\s*[0-9]+|@\[node:([^\]]+)\]`)

// Linked library skills are resolved separately. Reject unsupported canvas
// skill and character references before quoting so none are silently ignored.
func validateTeamGenerationReferences(document map[string]any, target operations.GenerationTarget, allowLinkedSkills ...bool) error {
	allowSkills := len(allowLinkedSkills) > 0 && allowLinkedSkills[0]
	allowCharacters := len(allowLinkedSkills) > 1 && allowLinkedSkills[1]
	if (!allowSkills && strings.Contains(target.Prompt, "@[skill:")) || strings.Contains(target.Prompt, "@[asset:") || strings.Contains(target.Prompt, "@技能") {
		return ErrGenerationMode
	}
	nodes := map[string]map[string]any{}
	for _, raw := range arrayValues(document["nodes"]) {
		node, _ := raw.(map[string]any)
		id, _ := node["id"].(string)
		if id != "" {
			nodes[id] = node
		}
	}
	unsupported := func(id string) bool {
		node := nodes[id]
		metadata, _ := node["metadata"].(map[string]any)
		return node["type"] == "skill" || (metadata["workflowKind"] == "character" && !allowCharacters)
	}
	for _, match := range unsupportedTeamGenerationMention.FindAllStringSubmatch(target.Prompt, -1) {
		if len(match) < 2 || (match[1] == "" && !(allowCharacters && strings.HasPrefix(match[0], "@角色"))) || (match[1] != "" && unsupported(match[1])) {
			return ErrGenerationMode
		}
	}
	incoming := map[string][]string{}
	queue := []string{target.NodeID}
	for _, raw := range arrayValues(document["connections"]) {
		edge, _ := raw.(map[string]any)
		from, _ := edge["fromNodeId"].(string)
		to, _ := edge["toNodeId"].(string)
		incoming[to] = append(incoming[to], from)
		if from == target.NodeID && nodes[to]["type"] == "config" {
			queue = append(queue, to)
		}
	}
	seen := map[string]bool{}
	for len(queue) > 0 {
		id := queue[0]
		queue = queue[1:]
		if seen[id] {
			continue
		}
		seen[id] = true
		for _, source := range incoming[id] {
			if unsupported(source) {
				return ErrGenerationMode
			}
			if nodes[source]["type"] == "config" {
				queue = append(queue, source)
			}
		}
	}
	return nil
}

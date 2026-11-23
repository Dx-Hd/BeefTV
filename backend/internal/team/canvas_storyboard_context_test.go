package team

import (
	"encoding/json"
	"strings"
	"testing"
)

func storyboardContextFixture(t *testing.T) map[string]any {
	t.Helper()
	var document map[string]any
	if err := json.Unmarshal([]byte(`{"id":"canvas","revision":7,"nodes":[{"id":"script","type":"script","title":"分镜","metadata":{"model":"fixture::model","composerContent":"剧情 @[node:text]","storyboardShotCount":"1","storyboardShotDuration":"5","storyboard":{"rows":[{"id":"old","shotNumber":1,"durationSeconds":5}]}}},{"id":"style","type":"text","title":"画风","metadata":{"workflowKind":"styleboard","stylePresetId":"animation","content":"手绘动画"}},{"id":"text","type":"text","title":"设定","metadata":{"content":"虚构的设定"}},{"id":"asset","type":"image","title":"道具","metadata":{"storageKey":"team/example","prompt":"一把伞"}}],"connections":[{"fromNodeId":"text","toNodeId":"script"}]}`), &document); err != nil {
		t.Fatal(err)
	}
	return document
}

func inspectStoryboardFixture(t *testing.T, document map[string]any) (storyboardContext, error) {
	t.Helper()
	raw, err := json.Marshal(document)
	if err != nil {
		t.Fatal(err)
	}
	return buildTeamStoryboardContextWithSkills(raw, "canvas", "script", "fixture::model", nil, nil)
}

func TestTeamStoryboardContextFreezesSourceAndRows(t *testing.T) {
	document := storyboardContextFixture(t)
	first, err := inspectStoryboardFixture(t, document)
	if err != nil {
		t.Fatal(err)
	}
	if first.ShotCount != 1 || first.ShotDuration != 5 || first.Rows != 1 || !strings.Contains(first.Prompt, "虚构的设定") || !strings.Contains(first.Prompt, "一把伞") || strings.Contains(first.Prompt, "team/example") {
		t.Fatalf("unexpected context: %+v", first)
	}
	nodes := document["nodes"].([]any)
	script := nodes[0].(map[string]any)["metadata"].(map[string]any)
	board := script["storyboard"].(map[string]any)
	board["rows"] = []any{}
	changedRows, err := inspectStoryboardFixture(t, document)
	if err != nil || changedRows.RowsHash == first.RowsHash || changedRows.ContextHash != first.ContextHash {
		t.Fatalf("row freeze failed: %+v %v", changedRows, err)
	}
	nodes[2].(map[string]any)["metadata"].(map[string]any)["content"] = "另一个设定"
	changedText, err := inspectStoryboardFixture(t, document)
	if err != nil || changedText.ContextHash == changedRows.ContextHash {
		t.Fatalf("text freeze failed: %+v %v", changedText, err)
	}
	nodes[3].(map[string]any)["metadata"].(map[string]any)["storageKey"] = "team/other"
	changedAsset, err := inspectStoryboardFixture(t, document)
	if err != nil || changedAsset.ContextHash == changedText.ContextHash || strings.Contains(changedAsset.Prompt, "team/other") {
		t.Fatalf("asset freeze failed: %+v %v", changedAsset, err)
	}
	nodes[1].(map[string]any)["metadata"].(map[string]any)["styleProfileJson"] = `{"description":"水彩","negativePrompt":"避免变形","coverUrl":"fixture-private-cover"}`
	profile, err := inspectStoryboardFixture(t, document)
	if err != nil || profile.ContextHash == changedAsset.ContextHash || !strings.Contains(profile.Prompt, "避免变形") || strings.Contains(profile.Prompt, "fixture-private-cover") {
		t.Fatalf("style profile freeze failed: %+v %v", profile, err)
	}
}

func TestTeamStoryboardConnectedTextResources(t *testing.T) {
	for _, kind := range []string{"markdown", "svg", "html", "panorama"} {
		t.Run(kind, func(t *testing.T) {
			document := storyboardContextFixture(t)
			document["nodes"].([]any)[2].(map[string]any)["type"] = kind
			context, err := inspectStoryboardFixture(t, document)
			if err != nil || !strings.Contains(context.Prompt, "虚构的设定") {
				t.Fatalf("connected %s reference: %+v %v", kind, context, err)
			}
		})
	}
}

func TestTeamStoryboardConnectedMediaLabelsAndPrompt(t *testing.T) {
	document := storyboardContextFixture(t)
	nodes := document["nodes"].([]any)
	script := nodes[0].(map[string]any)["metadata"].(map[string]any)
	script["composerContent"] = "剧情 @文本1 @[node:asset] @图片1 @绘图1 @视频1 @音频1 @角色1"
	nodes[3].(map[string]any)["metadata"].(map[string]any)["storageKey"] = "resource:picture"
	document["nodes"] = append(nodes,
		map[string]any{"id": "drawing", "type": "drawing", "title": "草图", "metadata": map[string]any{"drawingId": "saved", "drawingRevision": 1}},
		map[string]any{"id": "video", "type": "video", "title": "短片", "metadata": map[string]any{"storageKey": "resource:video"}},
		map[string]any{"id": "audio", "type": "audio", "title": "音乐", "metadata": map[string]any{"storageKey": "resource:audio", "content": "/api/resources/audio/file"}},
		map[string]any{"id": "person", "type": "image", "title": "阿甲", "metadata": map[string]any{"workflowKind": "character", "characterAssetId": "char", "characterVersionId": "v1", "characterName": "阿甲", "characterDefinition": map[string]any{"role": "主角"}}},
	)
	for _, id := range []string{"asset", "drawing", "video", "audio", "person"} {
		document["connections"] = append(document["connections"].([]any), map[string]any{"fromNodeId": id, "toNodeId": "script"})
	}
	raw, _ := json.Marshal(document)
	context, err := buildTeamStoryboardContextWithSkills(raw, "canvas", "script", "fixture::model", nil, nil, func(node storyboardCanvasNode, kind string) (string, error) {
		return "proof-" + node.ID, nil
	})
	if err != nil {
		t.Fatal(err)
	}
	for _, expected := range []string{"虚构的设定", "@图片1", "@绘图1", "@视频1", "@音频1", "@角色1", `"label":"图片1"`, `"label":"绘图1"`, `"label":"视频1"`, `"label":"音频1"`, `"label":"角色1"`, "模型不可读取媒体内容"} {
		if !strings.Contains(context.Prompt, expected) {
			t.Fatalf("missing %q in %s", expected, context.Prompt)
		}
	}
	if strings.Contains(context.Prompt, "resource:picture") || strings.Contains(context.Prompt, "proof-asset") || !context.ConnectedAssetIDs["drawing"] {
		t.Fatal("private proof or drawing identity mismatch")
	}
	changed, err := buildTeamStoryboardContextWithSkills(raw, "canvas", "script", "fixture::model", nil, nil, func(node storyboardCanvasNode, kind string) (string, error) { return "different-" + node.ID, nil })
	if err != nil || changed.ContextHash == context.ContextHash || changed.Prompt != context.Prompt {
		t.Fatalf("media proof did not freeze independently: %v", err)
	}
}

func TestTeamStoryboardConfigInputsTakePrecedence(t *testing.T) {
	document := storyboardContextFixture(t)
	nodes := document["nodes"].([]any)
	nodes[0].(map[string]any)["metadata"].(map[string]any)["composerContent"] = "剧情 @文本1"
	document["nodes"] = append(nodes, map[string]any{"id": "config", "type": "config"}, map[string]any{"id": "config-text", "type": "text", "title": "配置设定", "metadata": map[string]any{"content": "配置来源"}})
	document["connections"] = append(document["connections"].([]any), map[string]any{"fromNodeId": "script", "toNodeId": "config"}, map[string]any{"fromNodeId": "config-text", "toNodeId": "config"})
	context, err := inspectStoryboardFixture(t, document)
	if err != nil || !strings.Contains(context.Prompt, "配置来源") || strings.Contains(context.Prompt, "虚构的设定") {
		t.Fatalf("configuration references: %+v %v", context, err)
	}
}

func TestTeamStoryboardContextRejectsUnsupportedOrStaleInput(t *testing.T) {
	for _, test := range []struct {
		name   string
		change func(map[string]any)
	}{
		{"missing style", func(doc map[string]any) {
			doc["nodes"].([]any)[1].(map[string]any)["metadata"].(map[string]any)["stylePresetId"] = ""
		}},
		{"unconnected mention", func(doc map[string]any) { doc["connections"] = []any{} }},
		{"non-text connected source", func(doc map[string]any) {
			doc["connections"] = append(doc["connections"].([]any), map[string]any{"fromNodeId": "asset", "toNodeId": "script"})
		}},
		{"asset mention", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["composerContent"] = "剧情 @[asset:x]"
		}},
		{"numbered asset mention", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["composerContent"] = "剧情 @图片1"
		}},
		{"attached skill", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["skillIds"] = []any{"fixture-skill"}
		}},
		{"model changed", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["model"] = "fixture::other"
		}},
		{"advanced options", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["textOptions"] = map[string]any{"thinking": true}
		}},
		{"invalid shot count", func(doc map[string]any) {
			doc["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["storyboardShotCount"] = "999"
		}},
		{"duplicate node", func(doc map[string]any) { doc["nodes"] = append(doc["nodes"].([]any), doc["nodes"].([]any)[0]) }},
	} {
		t.Run(test.name, func(t *testing.T) {
			document := storyboardContextFixture(t)
			test.change(document)
			if _, err := inspectStoryboardFixture(t, document); err == nil {
				t.Fatal("unsupported context accepted")
			}
		})
	}
}

package team

import (
	"encoding/json"
	"fmt"
	"testing"
)

func groupImportManifest(projects string) []byte {
	return []byte(fmt.Sprintf(`{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[%s]}`, projects))
}

func groupImportProject(id, nodes string) string {
	return fmt.Sprintf(`{"project":{"id":%q,"title":"groups","nodes":%s,"connections":[]},"files":[]}`, id, nodes)
}

func TestCanvasImportNestedGroupRelationships(t *testing.T) {
	const nodes = `[{"id":"leaf","type":"text","parentId":"inner","position":{"x":123,"y":-45},"metadata":{"content":"hello"}},{"id":"inner","type":"frame","parentId":"middle","position":{"x":110,"y":-60},"metadata":{"frame":{"collapsed":false,"expandedWidth":220,"expandedHeight":180}}},{"id":"outer","type":"frame","position":{"x":10,"y":20},"metadata":{}},{"id":"middle","type":"frame","parentId":"outer","position":{"x":80,"y":-70},"metadata":{}}]`
	cases := []struct {
		name, projects string
		valid          bool
	}{
		{"three levels", groupImportProject("p", nodes), true},
		{"missing", groupImportProject("p", `[{"id":"a","type":"text","parentId":"other","metadata":{}}]`), false},
		{"wrong type", groupImportProject("p", `[{"id":"a","type":"text","parentId":"b","metadata":{}},{"id":"b","type":"text","metadata":{}}]`), false},
		{"non-string parent", groupImportProject("p", `[{"id":"a","type":"text","parentId":3,"metadata":{}}]`), false},
		{"self-cycle", groupImportProject("p", `[{"id":"a","type":"frame","parentId":"a","metadata":{}}]`), false},
		{"long cycle", groupImportProject("p", `[{"id":"a","type":"frame","parentId":"b","metadata":{}},{"id":"b","type":"frame","parentId":"c","metadata":{}},{"id":"c","type":"frame","parentId":"a","metadata":{}}]`), false},
		{"cross canvas", groupImportProject("p", `[{"id":"a","type":"text","parentId":"other","metadata":{}}]`) + "," + groupImportProject("q", `[{"id":"other","type":"frame","metadata":{}}]`), false},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			archive := testCanvasImportArchive(t, [2]string{"projects.json", string(groupImportManifest(tc.projects))})
			prepared, err := openTeamCanvasImportArchive(archive)
			var projection *canvasImportProjection
			if err == nil {
				projection, err = projectCanvasImport(prepared, nil)
			}
			if (err == nil) != tc.valid {
				t.Fatalf("valid=%v err=%v", tc.valid, err)
			}
			if err != nil {
				return
			}
			got := projection.projects[0].value["nodes"].([]any)
			wantParent := []string{"inner", "middle", "", "outer"}
			wantX := []string{"123", "110", "10", "80"}
			wantY := []string{"-45", "-60", "20", "-70"}
			for i, raw := range got {
				node := raw.(map[string]any)
				parent, _ := node["parentId"].(string)
				position := node["position"].(map[string]any)
				if parent != wantParent[i] || position["x"].(json.Number).String() != wantX[i] || position["y"].(json.Number).String() != wantY[i] {
					t.Fatalf("node %d changed: %v", i, node)
				}
			}
		})
	}
}

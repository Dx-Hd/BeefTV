package team

import (
	"archive/zip"
	"bytes"
	"encoding/binary"
	"encoding/json"
	"image"
	"image/jpeg"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/model"
)

func testCanvasImportArchive(t *testing.T, entries ...[2]string) []byte {
	t.Helper()
	var buffer bytes.Buffer
	writer := zip.NewWriter(&buffer)
	for _, entry := range entries {
		file, err := writer.Create(entry[0])
		if err != nil {
			t.Fatal(err)
		}
		if _, err := file.Write([]byte(entry[1])); err != nil {
			t.Fatal(err)
		}
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func TestCanvasImportRejectsAmbiguousOrUnsupportedArchives(t *testing.T) {
	manifest := `{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[{"project":{"id":"old","title":"fixture","nodes":[],"connections":[]},"files":[]}]}`
	for _, entries := range [][][2]string{
		{{"projects.json", manifest}, {"projects.json", manifest}},
		{{"projects.json", manifest}, {"safe/../escape", "x"}},
		{{"projects.json", manifest}, {"C:/escape", "x"}},
		{{"projects.json", `{"app":"infinite-canvas","app":"infinite-canvas","version":4,"projects":[]}`}},
		{{"projects.json", `{"app":"infinite-canvas","version":4,"projects":[{"project":{"id":"old","title":"fixture","nodes":[],"connections":[],"x":9007199254740993},"files":[]}]}`}},
		{{"projects.json", manifest}, {"team-assets.json", `{"version":1,"assets":[],"unsupported":true}`}},
	} {
		if _, err := openTeamCanvasImportArchive(testCanvasImportArchive(t, entries...)); err == nil {
			t.Fatalf("accepted invalid entries: %+v", entries)
		}
	}
}

func TestCanvasImportRemapsMentionsAndRejectsUnboundIdentity(t *testing.T) {
	manifest := `{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[{"project":{"id":"old","title":"fixture","nodes":[{"id":"n","type":"text","metadata":{"content":"@[asset:text-a]"}}],"connections":[]},"files":[]}]}`
	sidecar := `{"version":1,"assets":[{"document":{"id":"text-a","kind":"text","title":"text","teamRevision":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","data":{"content":"hello"}},"files":[]}]}`
	prepared, err := openTeamCanvasImportArchive(testCanvasImportArchive(t, [2]string{"projects.json", manifest}, [2]string{"team-assets.json", sidecar}))
	if err != nil {
		t.Fatal(err)
	}
	projected, err := projectCanvasImport(prepared, nil)
	if err != nil {
		t.Fatal(err)
	}
	raw, err := json.Marshal(projected.projects[0].value)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(raw, []byte("@[asset:text-a]")) || !bytes.Contains(raw, []byte("@[asset:"+projected.assetIDs[0]+"]")) {
		t.Fatalf("unmapped mention: %s", raw)
	}
	if _, err := remapCanvasImportValue(map[string]any{"characterAssetId": "unbound"}, canvasImportReferences{}); err == nil {
		t.Fatal("accepted unbound character asset")
	}
}

func TestCanvasImportRemapsMediaMentionsAcrossCanvases(t *testing.T) {
	var picture bytes.Buffer
	if err := jpeg.Encode(&picture, image.NewRGBA(image.Rect(0, 0, 2, 2)), nil); err != nil {
		t.Fatal(err)
	}
	text := json.RawMessage(`{"id":"first","nodes":[{"id":"text","type":"text","metadata":{"content":"见 @[asset:later-image]"}}],"connections":[]}`)
	media := json.RawMessage(`{"id":"second","nodes":[{"id":"image","type":"image","metadata":{"storageKey":"image:source","assetId":"later-image"}}],"connections":[]}`)
	for _, projects := range [][]CanvasImportProject{
		{{Document: text}, {Document: media}},
		{{Document: media}, {Document: text}},
	} {
		request := CanvasImportRequest{Projects: projects, Files: []CanvasImportFile{{Key: "image:source", MimeType: "image/jpeg", Data: picture.Bytes()}}}
		raw, err := json.Marshal(request)
		if err != nil {
			t.Fatal(err)
		}
		prepared, err := decodeCanvasImport(raw)
		if err != nil {
			t.Fatal(err)
		}
		projected, err := projectCanvasImport(prepared, []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "team-resource"}}})
		if err != nil {
			t.Fatal(err)
		}
		if len(projected.assetIDs) != 1 {
			t.Fatalf("assets = %v", projected.assetIDs)
		}
		var mention string
		for _, project := range projected.projects {
			for _, rawNode := range project.value["nodes"].([]any) {
				node := rawNode.(map[string]any)
				if node["id"] == "text" {
					mention, _ = node["metadata"].(map[string]any)["content"].(string)
				}
			}
		}
		if mention != "见 @[asset:"+projected.assetIDs[0]+"]" {
			t.Fatalf("remapped mention = %q", mention)
		}
	}
}

func TestCanvasImportRejectsImageMetadataMismatch(t *testing.T) {
	prepared := &canvasImportPrepared{
		assets:   []map[string]any{{"id": "source", "kind": "image", "data": map[string]any{"storageKey": "resource:source", "width": json.Number("3"), "height": json.Number("2"), "bytes": json.Number("3"), "mimeType": "image/png"}}},
		files:    []asset.CanvasImportFile{{Width: 2, Height: 2, Data: []byte("png")}},
		fileKeys: map[string]int{"resource:source": 0},
	}
	_, err := projectCanvasImport(prepared, []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "target"}}})
	if err == nil {
		t.Fatal("accepted image metadata that differs from the resource")
	}
}

func TestCanvasImportPreservesOnlyValidFrameParents(t *testing.T) {
	document := `{"id":"old","nodes":[{"id":"text","type":"text","parentId":"frame","metadata":{"content":"hello"}},{"id":"frame","type":"frame","metadata":{"frame":{"collapsed":false,"expandedWidth":760,"expandedHeight":520}}}],"connections":[]}`
	for _, test := range []struct {
		name, document string
		valid          bool
	}{
		{"group", document, true},
		{"missing parent", strings.Replace(document, `"parentId":"frame"`, `"parentId":"missing"`, 1), false},
		{"parent is not a frame", strings.Replace(document, `"parentId":"frame"`, `"parentId":"text"`, 1), false},
		{"frame contains itself", strings.Replace(document, `"id":"frame","type":"frame"`, `"id":"frame","type":"frame","parentId":"frame"`, 1), false},
		{"non-string parent", strings.Replace(document, `"parentId":"frame"`, `"parentId":{}`, 1), false},
		{"invalid dimensions", strings.Replace(document, `"expandedWidth":760`, `"expandedWidth":0`, 1), false},
		{"linked folder", strings.Replace(document, `"frame":{"collapsed"`, `"folder":{"assetFolderId":"other"},"frame":{"collapsed"`, 1), false},
	} {
		t.Run(test.name, func(t *testing.T) {
			manifest := `{"app":"infinite-canvas","version":4,"exportedAt":"fixture","projects":[{"project":` + test.document + `,"files":[]}]}`
			prepared, err := openTeamCanvasImportArchive(testCanvasImportArchive(t, [2]string{"projects.json", manifest}))
			if err == nil {
				var projected *canvasImportProjection
				projected, err = projectCanvasImport(prepared, nil)
				if err == nil && test.valid {
					nodes := projected.projects[0].value["nodes"].([]any)
					if nodes[0].(map[string]any)["parentId"] != "frame" || nodes[1].(map[string]any)["id"] != "frame" || projected.projects[0].id == "old" {
						t.Fatal("group relationship was not preserved in the new canvas")
					}
				}
			}
			if (err == nil) != test.valid {
				t.Fatalf("valid=%v err=%v", test.valid, err)
			}
		})
	}
}

func TestCanvasImportMediaValidation(t *testing.T) {
	var jpg bytes.Buffer
	if err := jpeg.Encode(&jpg, image.NewRGBA(image.Rect(0, 0, 2, 2)), nil); err != nil {
		t.Fatal(err)
	}
	var wav bytes.Buffer
	wav.WriteString("RIFF")
	_ = binary.Write(&wav, binary.LittleEndian, uint32(36+16000))
	wav.WriteString("WAVEfmt ")
	for _, value := range []any{uint32(16), uint16(1), uint16(1), uint32(8000), uint32(16000), uint16(2), uint16(16)} {
		_ = binary.Write(&wav, binary.LittleEndian, value)
	}
	wav.WriteString("data")
	_ = binary.Write(&wav, binary.LittleEndian, uint32(16000))
	wav.Write(make([]byte, 16000))
	mp3, err := os.ReadFile(filepath.Join("..", "app", "testdata", "managed-audio-fixture.mp3"))
	if err != nil {
		t.Fatal(err)
	}
	for _, test := range []struct {
		name, mime string
		data       []byte
		valid      bool
	}{
		{"jpeg", "image/jpeg", jpg.Bytes(), true},
		{"wav", "audio/wav", wav.Bytes(), true},
		{"mp3", "audio/mpeg", mp3, true},
		{"truncated mp3", "audio/mpeg", mp3[:len(mp3)-1], false},
		{"wav claimed mp3", "audio/mpeg", wav.Bytes(), false},
		{"jpeg claimed png", "image/png", jpg.Bytes(), false},
		{"wav claimed webp", "image/webp", wav.Bytes(), false},
		{"truncated wav", "audio/wav", wav.Bytes()[:60], false},
		{"truncated jpeg", "image/jpeg", jpg.Bytes()[:20], false},
		{"unsupported video", "video/mp4", []byte("ftyp"), false},
	} {
		t.Run(test.name, func(t *testing.T) {
			request := CanvasImportRequest{Projects: []CanvasImportProject{{Document: json.RawMessage(`{"id":"source","nodes":[],"connections":[]}`)}}, Files: []CanvasImportFile{{Key: "resource:media", MimeType: test.mime, Data: test.data}}}
			raw, err := json.Marshal(request)
			if err != nil {
				t.Fatal(err)
			}
			prepared, err := decodeCanvasImport(raw)
			if (err == nil) != test.valid {
				t.Fatalf("valid=%v err=%v", test.valid, err)
			}
			if test.name == "wav" && prepared.files[0].DurationMs != 1000 {
				t.Fatalf("wav duration=%d", prepared.files[0].DurationMs)
			}
			if test.name == "mp3" && prepared.files[0].DurationMs != 150 {
				t.Fatalf("mp3 duration=%d", prepared.files[0].DurationMs)
			}
		})
	}
	invalid := append([]byte(nil), wav.Bytes()...)
	binary.LittleEndian.PutUint16(invalid[32:34], 0)
	if _, ok := canvasImportWAVDuration(invalid); ok {
		t.Fatal("accepted invalid block alignment")
	}
	if canvasImportOptionalDurationMatches(json.Number("5000"), 1000) || canvasImportMediaLocatorMatches("/api/team/resources/other/file", "resource:expected") {
		t.Fatal("accepted mismatched media metadata")
	}
}

func TestCanvasImportMP3RejectsInvalidFramesAndDurationTags(t *testing.T) {
	data, err := os.ReadFile(filepath.Join("..", "app", "testdata", "managed-audio-fixture.mp3"))
	if err != nil {
		t.Fatal(err)
	}
	info := bytes.Index(data, []byte("Info"))
	encoder := bytes.Index(data, []byte("Lavc"))
	if info < 0 || encoder < 0 {
		t.Fatal("missing MP3 fixture headers")
	}
	for _, test := range []struct {
		name   string
		mutate func([]byte) []byte
	}{
		{"truncated ID3", func(b []byte) []byte { b[9] = 127; return b[:20] }},
		{"invalid ID3 size", func(b []byte) []byte { b[6] = 128; return b }},
		{"truncated frame", func(b []byte) []byte { return b[:len(b)-1] }},
		{"incorrect frame count", func(b []byte) []byte { binary.BigEndian.PutUint32(b[info+8:info+12], 1000); return b }},
		{"incorrect byte count", func(b []byte) []byte { binary.BigEndian.PutUint32(b[info+12:info+16], 1); return b }},
		{"impossible encoder padding", func(b []byte) []byte { b[encoder+21], b[encoder+22], b[encoder+23] = 255, 255, 255; return b }},
		{"trailing bytes", func(b []byte) []byte { return append(b, 0) }},
	} {
		t.Run(test.name, func(t *testing.T) {
			if duration, ok := canvasImportMP3Duration(test.mutate(append([]byte(nil), data...))); ok {
				t.Fatalf("accepted invalid MP3 duration=%d", duration)
			}
		})
	}
	if duration, ok := canvasImportMP3Duration(append(append([]byte(nil), data...), append([]byte("TAG"), make([]byte, 125)...)...)); !ok || duration != 150 {
		t.Fatalf("valid ID3v1 trailer rejected: duration=%d valid=%v", duration, ok)
	}
}

func TestCanvasImportMediaBindings(t *testing.T) {
	fixture := func() *canvasImportPrepared {
		return &canvasImportPrepared{
			request:  CanvasImportRequest{Projects: []CanvasImportProject{{}}},
			projects: []map[string]any{{"id": "source", "nodes": []any{map[string]any{"id": "audio", "type": "audio", "metadata": map[string]any{"assetId": "asset", "storageKey": "resource:audio", "content": "/api/team/resources/audio/file", "durationMs": json.Number("1000"), "bytes": json.Number("3"), "mimeType": "audio/wav"}}}, "connections": []any{}}},
			assets:   []map[string]any{{"id": "asset", "kind": "audio", "data": map[string]any{"storageKey": "resource:audio", "url": "/api/team/resources/audio/file", "durationMs": json.Number("1000"), "bytes": json.Number("3"), "mimeType": "audio/wav"}}},
			files:    []asset.CanvasImportFile{{Kind: "audio", MimeType: "audio/wav", Data: []byte("wav"), DurationMs: 1000}}, fileKeys: map[string]int{"resource:audio": 0},
		}
	}
	staged := []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "new-resource"}}}
	for _, test := range []struct {
		name   string
		mutate func(*canvasImportPrepared)
		valid  bool
	}{
		{"matching audio", func(*canvasImportPrepared) {}, true},
		{"different kind", func(p *canvasImportPrepared) { p.files[0].Kind = "image" }, false},
		{"different mime", func(p *canvasImportPrepared) { p.assets[0]["data"].(map[string]any)["mimeType"] = "image/png" }, false},
		{"different duration", func(p *canvasImportPrepared) {
			p.assets[0]["data"].(map[string]any)["durationMs"] = json.Number("5000")
		}, false},
		{"different asset locator", func(p *canvasImportPrepared) {
			p.assets[0]["data"].(map[string]any)["url"] = "/api/team/resources/another/file"
		}, false},
		{"different node locator", func(p *canvasImportPrepared) {
			p.projects[0]["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["content"] = "/api/team/resources/another/file"
		}, false},
		{"different node bytes", func(p *canvasImportPrepared) {
			p.projects[0]["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["bytes"] = json.Number("4")
		}, false},
		{"missing sidecar asset", func(p *canvasImportPrepared) {
			p.hasAssetSidecar = true
			p.projects[0]["nodes"].([]any)[0].(map[string]any)["metadata"].(map[string]any)["assetId"] = "missing"
		}, false},
		{"node binds different existing asset", func(p *canvasImportPrepared) {
			p.assets[0]["data"].(map[string]any)["storageKey"] = "resource:other"
			p.fileKeys["resource:other"] = 0
			p.assets[0]["data"].(map[string]any)["url"] = "/api/team/resources/other/file"
		}, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			prepared := fixture()
			test.mutate(prepared)
			_, err := projectCanvasImport(prepared, staged)
			if (err == nil) != test.valid {
				t.Fatalf("valid=%v err=%v", test.valid, err)
			}
		})
	}
}

func TestCanvasImportAssetCoverArchiveRoundTrip(t *testing.T) {
	var primary, cover bytes.Buffer
	if err := jpeg.Encode(&primary, image.NewRGBA(image.Rect(0, 0, 2, 2)), nil); err != nil {
		t.Fatal(err)
	}
	if err := jpeg.Encode(&cover, image.NewRGBA(image.Rect(0, 0, 3, 3)), nil); err != nil {
		t.Fatal(err)
	}
	manifest, err := json.Marshal(map[string]any{"app": "infinite-canvas", "version": 4, "exportedAt": "fixture", "projects": []any{map[string]any{"project": map[string]any{"id": "source", "title": "fixture", "nodes": []any{map[string]any{"id": "image", "type": "image", "metadata": map[string]any{"assetId": "asset", "storageKey": "resource:primary"}}}, "connections": []any{}}, "files": []any{}}}})
	if err != nil {
		t.Fatal(err)
	}
	sidecar, err := json.Marshal(map[string]any{"version": 1, "assets": []any{map[string]any{"document": map[string]any{"id": "asset", "kind": "image", "title": "fixture", "teamRevision": strings.Repeat("a", 64), "coverUrl": "/api/team/resources/cover/file", "data": map[string]any{"storageKey": "resource:primary", "dataUrl": "/api/team/resources/primary/file", "width": 2, "height": 2, "bytes": primary.Len(), "mimeType": "image/jpeg"}}, "files": []any{map[string]any{"storageKey": "resource:primary", "path": "primary.jpg", "mimeType": "image/jpeg", "bytes": primary.Len()}, map[string]any{"storageKey": "resource:cover", "path": "cover.jpg", "mimeType": "image/jpeg", "bytes": cover.Len()}}}}})
	if err != nil {
		t.Fatal(err)
	}
	archive := testCanvasImportArchive(t, [2]string{"projects.json", string(manifest)}, [2]string{"team-assets.json", string(sidecar)}, [2]string{"primary.jpg", primary.String()}, [2]string{"cover.jpg", cover.String()})
	prepared, err := openTeamCanvasImportArchive(archive)
	if err != nil {
		t.Fatal(err)
	}
	staged := make([]asset.CanvasImportStageItem, len(prepared.files))
	for key, index := range prepared.fileKeys {
		staged[index].Resource.ID = "fresh-" + strings.TrimPrefix(key, "resource:")
	}
	projected, err := projectCanvasImport(prepared, staged)
	if err != nil {
		t.Fatal(err)
	}
	var imported map[string]any
	if err := json.Unmarshal(projected.assets[0], &imported); err != nil {
		t.Fatal(err)
	}
	if imported["coverUrl"] != "/api/team/resources/fresh-cover/file" || imported["data"].(map[string]any)["storageKey"] != "resource:fresh-primary" {
		t.Fatalf("cover or image not rebound: %+v", imported)
	}
}

func TestCanvasImportRebindsIndependentAssetCovers(t *testing.T) {
	for _, prefix := range []string{"/api/team/resources/", "/api/resources/"} {
		t.Run(prefix, func(t *testing.T) {
			prepared := &canvasImportPrepared{
				request:  CanvasImportRequest{Projects: []CanvasImportProject{{}}},
				projects: []map[string]any{{"id": "source", "nodes": []any{map[string]any{"id": "audio", "type": "audio", "metadata": map[string]any{"assetId": "asset", "storageKey": "resource:audio", "durationMs": json.Number("1000")}}}, "connections": []any{}}},
				assets:   []map[string]any{{"id": "asset", "kind": "audio", "coverUrl": prefix + "cover/file", "data": map[string]any{"storageKey": "resource:audio", "durationMs": json.Number("1000"), "bytes": json.Number("3"), "mimeType": "audio/wav"}}},
				files:    []asset.CanvasImportFile{{Kind: "audio", MimeType: "audio/wav", Data: []byte("wav"), DurationMs: 1000}, {Kind: "image", MimeType: "image/png", Data: []byte("cover")}}, fileKeys: map[string]int{"resource:audio": 0, "resource:cover": 1},
			}
			staged := []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "fresh-audio"}}, {Resource: model.Resource{ID: "fresh-cover"}}}
			projected, err := projectCanvasImport(prepared, staged)
			if err != nil {
				t.Fatal(err)
			}
			var imported map[string]any
			if err := json.Unmarshal(projected.assets[0], &imported); err != nil {
				t.Fatal(err)
			}
			if imported["coverUrl"] != "/api/team/resources/fresh-cover/file" {
				t.Fatalf("cover not rebound: %v", imported["coverUrl"])
			}
		})
	}
	for _, invalid := range []string{"/api/resources/missing/file", "/api/resources/cover/file?token=fixture", "/api/team/resources/cover%2Fother/file"} {
		refs := canvasImportReferences{files: map[string]string{"resource:cover": "resource:new"}, used: map[string]bool{}}
		if _, err := remapCanvasImportValue(invalid, refs); err == nil {
			t.Fatalf("accepted invalid cover reference %q", invalid)
		}
	}
}

func TestCanvasImportMP3NormalizesDuration(t *testing.T) {
	fixture := func(duration string) *canvasImportPrepared {
		return &canvasImportPrepared{
			request:  CanvasImportRequest{Projects: []CanvasImportProject{{}}},
			projects: []map[string]any{{"id": "source", "nodes": []any{map[string]any{"id": "audio", "type": "audio", "metadata": map[string]any{"storageKey": "resource:audio", "durationMs": json.Number(duration)}}}, "connections": []any{}}},
			assets:   []map[string]any{{"id": "asset", "kind": "audio", "data": map[string]any{"storageKey": "resource:audio", "durationMs": json.Number(duration), "bytes": json.Number("3"), "mimeType": "audio/mpeg"}}},
			files:    []asset.CanvasImportFile{{Kind: "audio", MimeType: "audio/mpeg", Data: []byte("mp3"), DurationMs: 150}}, fileKeys: map[string]int{"resource:audio": 0},
		}
	}
	staged := []asset.CanvasImportStageItem{{Resource: model.Resource{ID: "new-resource"}}}
	projected, err := projectCanvasImport(fixture("216"), staged)
	if err != nil {
		t.Fatal(err)
	}
	node := projected.projects[0].value["nodes"].([]any)[0].(map[string]any)
	if got := node["metadata"].(map[string]any)["durationMs"]; got != json.Number("150") {
		t.Fatalf("node duration=%v", got)
	}
	var importedAsset struct {
		Data struct {
			Duration int64 `json:"durationMs"`
		} `json:"data"`
	}
	if err := json.Unmarshal(projected.assets[0], &importedAsset); err != nil || importedAsset.Data.Duration != 150 {
		t.Fatalf("asset duration=%d err=%v", importedAsset.Data.Duration, err)
	}
	if _, err := projectCanvasImport(fixture("5000"), staged); err == nil {
		t.Fatal("accepted forged MP3 duration")
	}
}

func TestCanvasImportNumberPrecision(t *testing.T) {
	for _, raw := range []string{`{"n":0.1}`, `{"n":1e-7}`, `{"n":9007199254740991}`} {
		if !canvasImportUniqueJSON([]byte(raw)) {
			t.Fatalf("rejected exact number: %s", raw)
		}
	}
	for _, raw := range []string{`{"n":9007199254740993}`, `{"n":0.10000000000000001}`, `{"n":1e999}`} {
		if canvasImportUniqueJSON([]byte(raw)) {
			t.Fatalf("accepted rounded number: %s", raw)
		}
	}
}

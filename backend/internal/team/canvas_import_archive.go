package team

import (
	"archive/zip"
	"bytes"
	"encoding/json"
	"io"
	"path"
	"reflect"
	"strings"
)

func canvasImportDecodeStrict(raw []byte, target any) error {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	return decoder.Decode(target)
}

type canvasImportArchiveFile struct {
	StorageKey string `json:"storageKey"`
	Path       string `json:"path"`
	MimeType   string `json:"mimeType"`
	Bytes      int64  `json:"bytes"`
}

func canvasImportArchivePath(name string) (string, bool) {
	if name == "" || strings.ContainsAny(name, "\\\x00:") || strings.HasPrefix(name, "/") {
		return "", false
	}
	for _, part := range strings.Split(name, "/") {
		if part == ".." {
			return "", false
		}
	}
	clean := path.Clean(name)
	return clean, clean != "." && clean != ".." && !strings.HasPrefix(clean, "../")
}

type canvasImportArchiveDrawing struct {
	Version          int             `json:"version"`
	Engine           string          `json:"engine"`
	DrawingID        string          `json:"drawingId"`
	Snapshot         json.RawMessage `json:"snapshot"`
	Revision         int64           `json:"revision"`
	UpdatedAt        string          `json:"updatedAt"`
	ShapeCount       int             `json:"shapeCount"`
	PageCount        int             `json:"pageCount"`
	PreviewPath      string          `json:"previewPath"`
	GenerationRender *struct {
		Path       string `json:"path"`
		PageID     string `json:"pageId"`
		Width      int    `json:"width"`
		Height     int    `json:"height"`
		MimeType   string `json:"mimeType"`
		Background string `json:"background"`
	} `json:"generationRender"`
}

func openTeamCanvasImportArchive(raw []byte) (*canvasImportPrepared, error) {
	if len(raw) == 0 || len(raw) > CanvasImportMaxRequestBytes {
		return nil, canvasImportInvalid("画布备份超过当前导入大小限制")
	}
	archive, err := zip.NewReader(bytes.NewReader(raw), int64(len(raw)))
	if err != nil || len(archive.File) > 256 {
		return nil, canvasImportInvalid("画布备份已损坏或文件过多")
	}
	files := make(map[string][]byte, len(archive.File))
	var total int64
	for _, entry := range archive.File {
		name := entry.Name
		clean, valid := canvasImportArchivePath(name)
		if !valid || entry.FileInfo().IsDir() || !entry.Mode().IsRegular() {
			return nil, canvasImportInvalid("画布备份包含无效路径")
		}
		if _, exists := files[clean]; exists {
			return nil, canvasImportInvalid("画布备份包含重复文件")
		}
		if entry.UncompressedSize64 > 8<<20 {
			return nil, canvasImportInvalid("画布备份中的文件过大")
		}
		source, err := entry.Open()
		if err != nil {
			return nil, canvasImportInvalid("画布备份无法解压")
		}
		data, readErr := io.ReadAll(io.LimitReader(source, 8<<20+1))
		closeErr := source.Close()
		if readErr != nil || closeErr != nil || len(data) > 8<<20 || uint64(len(data)) != entry.UncompressedSize64 {
			return nil, canvasImportInvalid("画布备份文件不完整")
		}
		total += int64(len(data))
		if total > 10<<20 {
			return nil, canvasImportInvalid("画布备份解压后超过当前限制")
		}
		files[clean] = data
	}
	manifestRaw := files["projects.json"]
	if !canvasImportUniqueJSON(manifestRaw) {
		return nil, canvasImportInvalid("画布备份元数据无效")
	}
	var manifest struct {
		App          string            `json:"app"`
		Version      int               `json:"version"`
		ExportedAt   string            `json:"exportedAt"`
		Folders      []json.RawMessage `json:"folders"`
		SkippedFiles []json.RawMessage `json:"skippedFiles"`
		Projects     []struct {
			Project          json.RawMessage              `json:"project"`
			Files            []canvasImportArchiveFile    `json:"files"`
			DrawingDocuments []canvasImportArchiveDrawing `json:"drawingDocuments"`
		} `json:"projects"`
	}
	if err := canvasImportDecodeStrict(manifestRaw, &manifest); err != nil || manifest.App != "infinite-canvas" || manifest.Version != 4 || len(manifest.Folders) != 0 || len(manifest.SkippedFiles) != 0 {
		return nil, canvasImportInvalid("当前仅支持完整的 v4 画布备份")
	}
	request := CanvasImportRequest{}
	usedPaths := map[string]bool{"projects.json": true}
	fileByKey := map[string]int{}
	addFile := func(key, name, mime string, expected int64) error {
		clean, valid := canvasImportArchivePath(name)
		data, ok := files[clean]
		if !valid || !ok || !canvasImportSupportedMedia(mime) || len(data) == 0 || (expected > 0 && int64(len(data)) != expected) {
			return canvasImportInvalid("归档缺少完整的受支持媒体资源")
		}
		usedPaths[clean] = true
		if index, ok := fileByKey[key]; ok {
			if request.Files[index].MimeType != mime || !bytes.Equal(request.Files[index].Data, data) {
				return canvasImportInvalid("同一资源身份对应不同文件")
			}
			return nil
		}
		fileByKey[key] = len(request.Files)
		request.Files = append(request.Files, CanvasImportFile{Key: key, MimeType: mime, Data: data})
		return nil
	}
	var drawingJSON []any
	for _, source := range manifest.Projects {
		if source.Files == nil {
			return nil, canvasImportInvalid("画布资源清单缺失")
		}
		project := CanvasImportProject{Document: source.Project}
		for _, file := range source.Files {
			key, mime := file.StorageKey, file.MimeType
			supported := strings.HasPrefix(key, "resource:") && len(key) > len("resource:")
			for _, kind := range []string{"image", "audio", "video"} {
				prefix := kind + ":"
				if strings.HasPrefix(key, prefix) && len(key) > len(prefix) && strings.HasPrefix(mime, kind+"/") {
					supported = true
				}
			}
			if !supported || file.Bytes <= 0 {
				return nil, canvasImportInvalid("归档含未支持的媒体身份")
			}
			if err := addFile(file.StorageKey, file.Path, file.MimeType, file.Bytes); err != nil {
				return nil, err
			}
		}
		for _, drawing := range source.DrawingDocuments {
			if drawing.Version != 2 || drawing.Engine != "excalidraw" {
				return nil, canvasImportInvalid("暂不支持该绘图格式")
			}
			item := CanvasImportDrawing{DrawingID: drawing.DrawingID, Revision: drawing.Revision, Snapshot: drawing.Snapshot, ShapeCount: drawing.ShapeCount, PageCount: drawing.PageCount}
			if drawing.PreviewPath != "" {
				item.PreviewKey = "drawing-preview:" + drawing.PreviewPath
				if err := addFile(item.PreviewKey, drawing.PreviewPath, "image/png", 0); err != nil {
					return nil, err
				}
			}
			if drawing.GenerationRender != nil {
				render := drawing.GenerationRender
				key := "drawing-render:" + render.Path
				if err := addFile(key, render.Path, render.MimeType, 0); err != nil {
					return nil, err
				}
				item.Render = &CanvasImportRender{Key: key, PageID: render.PageID, Width: render.Width, Height: render.Height, MimeType: render.MimeType, Background: render.Background}
			}
			project.Drawings = append(project.Drawings, item)
			encoded, _ := json.Marshal(drawing)
			var value any
			_ = json.Unmarshal(encoded, &value)
			drawingJSON = append(drawingJSON, value)
		}
		request.Projects = append(request.Projects, project)
	}
	if sidecar, ok := files["team-assets.json"]; ok {
		usedPaths["team-assets.json"] = true
		if !canvasImportUniqueJSON(sidecar) {
			return nil, canvasImportInvalid("团队素材清单无效")
		}
		var data struct {
			Version int `json:"version"`
			Assets  []struct {
				Document json.RawMessage           `json:"document"`
				Files    []canvasImportArchiveFile `json:"files"`
			} `json:"assets"`
		}
		if err := canvasImportDecodeStrict(sidecar, &data); err != nil || data.Version != 1 || data.Assets == nil {
			return nil, canvasImportInvalid("团队素材清单版本无效")
		}
		for _, item := range data.Assets {
			if item.Files == nil {
				return nil, canvasImportInvalid("团队素材文件清单缺失")
			}
			request.Assets = append(request.Assets, item.Document)
			for _, file := range item.Files {
				if !strings.HasPrefix(file.StorageKey, "resource:") || file.Bytes <= 0 {
					return nil, canvasImportInvalid("团队素材文件身份无效")
				}
				if err := addFile(file.StorageKey, file.Path, file.MimeType, file.Bytes); err != nil {
					return nil, err
				}
			}
		}
	}
	for name, data := range files {
		if usedPaths[name] {
			continue
		}
		if strings.HasPrefix(name, "projects/") && strings.Contains(name, "/drawings/") && strings.HasSuffix(name, ".json") && canvasImportUniqueJSON(data) {
			var candidate canvasImportArchiveDrawing
			if canvasImportDecodeStrict(data, &candidate) == nil {
				encoded, _ := json.Marshal(candidate)
				var value any
				_ = json.Unmarshal(encoded, &value)
				matched := false
				for _, expected := range drawingJSON {
					if reflect.DeepEqual(value, expected) {
						matched = true
						break
					}
				}
				if matched {
					continue
				}
			}
		}
		return nil, canvasImportInvalid("归档包含当前不支持恢复的内容")
	}
	encoded, err := json.Marshal(request)
	if err != nil {
		return nil, canvasImportInvalid("画布备份数据无效")
	}
	prepared, err := decodeCanvasImport(encoded)
	if err != nil {
		return nil, err
	}
	_, prepared.hasAssetSidecar = files["team-assets.json"]
	return prepared, nil
}

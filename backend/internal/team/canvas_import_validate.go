package team

import (
	"bytes"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	_ "image/jpeg"
	"image/png"
	"io"
	"math"
	"net/url"
	"regexp"
	"strconv"
	"strings"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/kernel"

	_ "golang.org/x/image/webp"
)

const CanvasImportMaxRequestBytes = 12 << 20

var canvasImportOperationPattern = regexp.MustCompile(`^[A-Za-z0-9._:-]{1,128}$`)
var canvasImportMentionPattern = regexp.MustCompile(`@\[asset:([^\]]+)\]`)
var canvasImportNumberPattern = regexp.MustCompile(`^(-?)(\d+)(?:\.(\d+))?(?:[eE]([+-]?\d+))?$`)
var canvasImportAssetRevisionPattern = regexp.MustCompile(`^[a-f0-9]{64}$`)

var canvasImportProjectFields = map[string]bool{
	"id": true, "revision": true, "remoteContentHash": true, "workspaceProjectId": true, "projectId": true, "folderId": true,
	"title": true, "canvasTitle": true, "createdAt": true, "updatedAt": true, "nodes": true, "connections": true,
	"chatSessions": true, "activeChatId": true, "starterMode": true, "appearance": true, "backgroundMode": true,
	"showImageInfo": true, "viewport": true, "directorScenes": true, "timeline": true,
}

var canvasImportNodeFields = map[string]bool{"id": true, "type": true, "title": true, "createdAt": true, "updatedAt": true, "position": true, "width": true, "height": true, "parentId": true, "metadata": true}

var canvasImportNodeMetadata = map[string]map[string]bool{
	"text":    {"content": true, "prompt": true, "composerContent": true, "richText": true, "fontSize": true, "status": true, "locked": true},
	"image":   {"content": true, "previewContent": true, "assetId": true, "storageKey": true, "mimeType": true, "bytes": true, "naturalWidth": true, "naturalHeight": true, "assetTags": true, "assetCategory": true, "status": true, "locked": true, "manualSize": true, "nodeRole": true, "resultOrigin": true},
	"audio":   {"content": true, "assetId": true, "storageKey": true, "mimeType": true, "bytes": true, "durationMs": true, "assetTags": true, "assetCategory": true, "status": true, "locked": true, "manualSize": true, "nodeRole": true, "resultOrigin": true},
	"video":   {"content": true, "previewContent": true, "assetId": true, "storageKey": true, "mimeType": true, "bytes": true, "naturalWidth": true, "naturalHeight": true, "durationMs": true, "hasAudio": true, "assetTags": true, "assetCategory": true, "status": true, "locked": true, "manualSize": true, "nodeRole": true, "resultOrigin": true},
	"drawing": {"drawingId": true, "drawingEngine": true, "drawingRevision": true, "drawingUpdatedAt": true, "drawingShapeCount": true, "drawingPageCount": true, "drawingPreviewUrl": true, "drawingPreviewStorageKey": true, "content": true, "status": true, "locked": true},
	"frame":   {"frame": true, "status": true, "locked": true},
}

type CanvasImportRequest struct {
	Projects []CanvasImportProject `json:"projects"`
	Assets   []json.RawMessage     `json:"assets"`
	Files    []CanvasImportFile    `json:"files"`
}

type CanvasImportProject struct {
	Document json.RawMessage       `json:"document"`
	Drawings []CanvasImportDrawing `json:"drawings"`
}

type CanvasImportDrawing struct {
	DrawingID  string              `json:"drawingId"`
	Revision   int64               `json:"revision"`
	Snapshot   json.RawMessage     `json:"snapshot"`
	ShapeCount int                 `json:"shapeCount"`
	PageCount  int                 `json:"pageCount"`
	PreviewKey string              `json:"previewKey,omitempty"`
	Render     *CanvasImportRender `json:"render,omitempty"`
}

type CanvasImportRender struct {
	Key        string `json:"key"`
	PageID     string `json:"pageId"`
	Width      int    `json:"width"`
	Height     int    `json:"height"`
	MimeType   string `json:"mimeType"`
	Background string `json:"background"`
}

type CanvasImportFile struct {
	Key      string `json:"key"`
	MimeType string `json:"mimeType"`
	Data     []byte `json:"data"`
}

type canvasImportPrepared struct {
	hasAssetSidecar bool
	request         CanvasImportRequest
	projects        []map[string]any
	assets          []map[string]any
	files           []asset.CanvasImportFile
	fileKeys        map[string]int
}

func canvasImportInvalid(message string) error {
	return kernel.BadAuthRequest(message)
}

func decodeCanvasImport(raw []byte) (*canvasImportPrepared, error) {
	if len(raw) == 0 || len(raw) > CanvasImportMaxRequestBytes || !canvasImportUniqueJSON(raw) {
		return nil, canvasImportInvalid("导入数据无效或超过当前支持的大小")
	}
	var request CanvasImportRequest
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil {
		return nil, canvasImportInvalid("导入数据格式无效")
	}
	if len(request.Projects) == 0 || len(request.Projects) > 8 || len(request.Assets) > 64 || len(request.Files) > 64 {
		return nil, canvasImportInvalid("当前仅支持少量画布、素材和媒体文件的导入")
	}
	prepared := &canvasImportPrepared{request: request, fileKeys: make(map[string]int)}
	var total int
	for _, file := range request.Files {
		if file.Key == "" || len(file.Key) > 1000 || !canvasImportSupportedMedia(file.MimeType) || len(file.Data) == 0 || len(file.Data) > 4<<20 {
			return nil, canvasImportInvalid("当前仅支持大小不超过 4MB 的 PNG、JPEG、WebP、WAV、MP3、MP4 和 WebM 文件")
		}
		if _, exists := prepared.fileKeys[file.Key]; exists {
			return nil, canvasImportInvalid("导入文件身份重复")
		}
		media := asset.CanvasImportFile{MimeType: file.MimeType, Data: file.Data}
		if strings.HasPrefix(file.MimeType, "image/") {
			config, format, err := image.DecodeConfig(bytes.NewReader(file.Data))
			if err != nil || "image/"+format != file.MimeType || config.Width < 1 || config.Height < 1 || int64(config.Width)*int64(config.Height) > 16_000_000 {
				return nil, canvasImportInvalid("图片类型或尺寸无效")
			}
			if _, _, err := image.Decode(bytes.NewReader(file.Data)); err != nil {
				return nil, canvasImportInvalid("图片文件内容不完整")
			}
			media.Kind, media.Width, media.Height = "image", config.Width, config.Height
		} else if strings.HasPrefix(file.MimeType, "video/") {
			var err error
			media, err = validateCanvasImportVideo(file.Data, file.MimeType)
			if err != nil {
				return nil, err
			}
		} else {
			duration, ok := canvasImportWAVDuration(file.Data)
			if file.MimeType == "audio/mpeg" {
				duration, ok = canvasImportMP3Duration(file.Data)
			}
			if !ok {
				return nil, canvasImportInvalid("音频无效或格式不受支持")
			}
			media.Kind, media.DurationMs = "audio", duration
		}
		total += len(file.Data)
		if total > 8<<20 {
			return nil, canvasImportInvalid("导入媒体文件总量超过当前限制")
		}
		prepared.fileKeys[file.Key] = len(prepared.files)
		prepared.files = append(prepared.files, media)
	}
	seenAssets := map[string]bool{}
	for _, rawAsset := range request.Assets {
		doc, err := canvasImportObject(rawAsset)
		if err != nil {
			return nil, err
		}
		id, _ := doc["id"].(string)
		kind, _ := doc["kind"].(string)
		revision, _ := doc["teamRevision"].(string)
		if !canvasImportAssetRevisionPattern.MatchString(revision) {
			return nil, canvasImportInvalid("团队素材版本无效")
		}
		if id == "" || seenAssets[id] || (kind != "text" && kind != "image" && kind != "audio" && kind != "video") {
			return nil, canvasImportInvalid("当前仅支持文字、图片、WAV 和 MP3 音频、MP4 和 WebM 视频素材")
		}
		if value, _ := doc["folderId"].(string); value != "" {
			return nil, canvasImportInvalid("暂不支持导入素材文件夹")
		}
		if !canvasImportEmpty(doc["primaryVersionId"]) || doc["pendingRemoteUpload"] == true || doc["portraitCertified"] == true {
			return nil, canvasImportInvalid("素材含当前不支持的版本或未完成上传")
		}
		assetData, ok := doc["data"].(map[string]any)
		if !ok {
			return nil, canvasImportInvalid("素材内容无效")
		}
		allowedData := map[string]bool{"content": true, "description": true}
		if kind == "image" {
			allowedData = map[string]bool{"dataUrl": true, "storageKey": true, "width": true, "height": true, "bytes": true, "mimeType": true, "description": true}
		} else if kind == "audio" {
			allowedData = map[string]bool{"url": true, "storageKey": true, "durationMs": true, "bytes": true, "mimeType": true, "description": true}
		} else if kind == "video" {
			allowedData = map[string]bool{"url": true, "storageKey": true, "width": true, "height": true, "durationMs": true, "hasAudio": true, "bytes": true, "mimeType": true, "description": true}
		}
		for key, value := range assetData {
			if !allowedData[key] && !canvasImportEmpty(value) {
				return nil, canvasImportInvalid("素材包含当前不支持的内容")
			}
		}
		seenAssets[id] = true
		prepared.assets = append(prepared.assets, doc)
	}
	seenProjects := map[string]bool{}
	for _, project := range request.Projects {
		doc, err := canvasImportObject(project.Document)
		if err != nil {
			return nil, err
		}
		for key, value := range doc {
			if !canvasImportProjectFields[key] && !canvasImportEmpty(value) {
				return nil, canvasImportInvalid("画布包含当前不支持的内容")
			}
		}
		if !canvasImportEmpty(doc["activeChatId"]) {
			return nil, canvasImportInvalid("暂不支持导入助手会话")
		}
		id, _ := doc["id"].(string)
		nodes, ok := doc["nodes"].([]any)
		if id == "" || seenProjects[id] || !ok || len(nodes) > 200 {
			return nil, canvasImportInvalid("画布身份或节点列表无效")
		}
		if value, _ := doc["projectId"].(string); value != "" {
			return nil, canvasImportInvalid("暂不支持导入关联项目的画布")
		}
		if value, _ := doc["folderId"].(string); value != "" {
			return nil, canvasImportInvalid("暂不支持导入画布文件夹")
		}
		for _, key := range []string{"timeline", "directorScenes", "chatSessions"} {
			if value := doc[key]; value != nil && !canvasImportEmpty(value) {
				return nil, canvasImportInvalid("暂不支持导入时间线、导演内容或助手会话")
			}
		}
		for _, rawNode := range nodes {
			node, ok := rawNode.(map[string]any)
			if !ok {
				return nil, canvasImportInvalid("画布节点无效")
			}
			for key, value := range node {
				if !canvasImportNodeFields[key] && !canvasImportEmpty(value) {
					return nil, canvasImportInvalid("画布节点包含当前不支持的内容")
				}
			}
			kind, _ := node["type"].(string)
			allowed, ok := canvasImportNodeMetadata[kind]
			if !ok {
				return nil, canvasImportInvalid("当前仅支持文字、图片、音频、视频、绘图和分组背板节点")
			}
			if parent := node["parentId"]; parent != nil && parent != "" {
				if _, ok := parent.(string); !ok {
					return nil, canvasImportInvalid("画布分组关系无效")
				}
			}
			if value, exists := node["metadata"]; exists && value != nil {
				metadata, ok := value.(map[string]any)
				if !ok {
					return nil, canvasImportInvalid("画布节点内容无效")
				}
				for key, child := range metadata {
					if !allowed[key] && !canvasImportEmpty(child) {
						return nil, canvasImportInvalid("画布节点包含当前不支持的内容")
					}
				}
				if kind == "frame" && !canvasImportValidFrame(metadata["frame"]) {
					return nil, canvasImportInvalid("画布分组背板无效")
				}
			}
		}
		seenProjects[id] = true
		prepared.projects = append(prepared.projects, doc)
	}
	return prepared, nil
}

func canvasImportValidFrame(value any) bool {
	if value == nil {
		return true
	}
	frame, ok := value.(map[string]any)
	if !ok {
		return false
	}
	for key, child := range frame {
		if key != "collapsed" && key != "expandedWidth" && key != "expandedHeight" && !canvasImportEmpty(child) {
			return false
		}
	}
	if _, ok := frame["collapsed"].(bool); !ok {
		return false
	}
	for _, key := range []string{"expandedWidth", "expandedHeight"} {
		number, ok := frame[key].(json.Number)
		if !ok {
			return false
		}
		value, err := number.Float64()
		if err != nil || math.IsNaN(value) || math.IsInf(value, 0) || value <= 0 {
			return false
		}
	}
	return true
}

func canvasImportSupportedMedia(mime string) bool {
	switch mime {
	case "image/png", "image/jpeg", "image/webp", "audio/wav", "audio/x-wav", "audio/mpeg", "video/mp4", "video/webm":
		return true
	default:
		return false
	}
}

func canvasImportWAVDuration(data []byte) (int64, bool) {
	if len(data) < 12 || string(data[:4]) != "RIFF" || string(data[8:12]) != "WAVE" || uint64(binary.LittleEndian.Uint32(data[4:8]))+8 != uint64(len(data)) {
		return 0, false
	}
	var channels, bits, align, encoding uint16
	var sampleRate, byteRate uint32
	var dataSize uint64
	var foundFormat, foundData bool
	for offset := uint64(12); offset < uint64(len(data)); {
		if offset+8 > uint64(len(data)) {
			return 0, false
		}
		size := uint64(binary.LittleEndian.Uint32(data[offset+4 : offset+8]))
		start := offset + 8
		end := start + size
		if end > uint64(len(data)) || end+(size&1) > uint64(len(data)) {
			return 0, false
		}
		switch string(data[offset : offset+4]) {
		case "fmt ":
			if foundFormat || size < 16 {
				return 0, false
			}
			foundFormat = true
			encoding = binary.LittleEndian.Uint16(data[start : start+2])
			channels = binary.LittleEndian.Uint16(data[start+2 : start+4])
			sampleRate = binary.LittleEndian.Uint32(data[start+4 : start+8])
			byteRate = binary.LittleEndian.Uint32(data[start+8 : start+12])
			align = binary.LittleEndian.Uint16(data[start+12 : start+14])
			bits = binary.LittleEndian.Uint16(data[start+14 : start+16])
		case "data":
			if foundData || size == 0 {
				return 0, false
			}
			foundData, dataSize = true, size
		}
		offset = end + (size & 1)
	}
	if !foundFormat || !foundData || channels < 1 || channels > 8 || sampleRate < 8000 || sampleRate > 192000 ||
		!((encoding == 1 && (bits == 8 || bits == 16 || bits == 24 || bits == 32)) || (encoding == 3 && (bits == 32 || bits == 64))) ||
		uint64(align) != uint64(channels)*uint64(bits)/8 || uint64(byteRate) != uint64(sampleRate)*uint64(align) || dataSize%uint64(align) != 0 {
		return 0, false
	}
	frames := dataSize / uint64(align)
	duration := int64((frames*1000 + uint64(sampleRate)/2) / uint64(sampleRate))
	return duration, duration > 0
}

func canvasImportMP3Duration(data []byte) (int64, bool) {
	start, end := 0, len(data)
	if len(data) >= 3 && string(data[:3]) == "ID3" {
		if len(data) < 10 || data[3] < 2 || data[3] > 4 || data[4] == 255 || data[6]|data[7]|data[8]|data[9] >= 128 {
			return 0, false
		}
		flags := data[5]
		if (data[3] == 2 && flags&0x3f != 0) || (data[3] == 3 && flags&0x1f != 0) || (data[3] == 4 && flags&0x0f != 0) {
			return 0, false
		}
		size := int(data[6])<<21 | int(data[7])<<14 | int(data[8])<<7 | int(data[9])
		start = 10 + size
		if start > end {
			return 0, false
		}
		if data[3] == 4 && flags&0x10 != 0 && (size < 10 || string(data[start-10:start-7]) != "3DI") {
			return 0, false
		}
	}
	if end-start >= 128 && string(data[end-128:end-125]) == "TAG" {
		end -= 128
	}
	var first []byte
	var rate, version, mono, samplesPerFrame, count int
	for offset := start; offset < end; {
		if end-offset < 4 {
			return 0, false
		}
		header := binary.BigEndian.Uint32(data[offset : offset+4])
		v, layer := int(header>>19&3), int(header>>17&3)
		bitrateIndex, rateIndex := int(header>>12&15), int(header>>10&3)
		if header&0xffe00000 != 0xffe00000 || v == 1 || layer != 1 || bitrateIndex == 0 || bitrateIndex == 15 || rateIndex == 3 {
			return 0, false
		}
		frameRate := []int{44100, 48000, 32000}[rateIndex]
		bitrates := []int{0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320}
		coefficient, frameSamples := 144, 1152
		if v != 3 {
			bitrates = []int{0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160}
			coefficient, frameSamples = 72, 576
			if v == 2 {
				frameRate /= 2
			} else {
				frameRate /= 4
			}
		}
		frameMono := 0
		if header>>6&3 == 3 {
			frameMono = 1
		}
		length := coefficient*bitrates[bitrateIndex]*1000/frameRate + int(header>>9&1)
		minimum := 4
		if header>>16&1 == 0 {
			minimum += 2
		}
		if v == 3 {
			if frameMono == 1 {
				minimum += 17
			} else {
				minimum += 32
			}
		} else if frameMono == 1 {
			minimum += 9
		} else {
			minimum += 17
		}
		if length < minimum || length > end-offset {
			return 0, false
		}
		if count == 0 {
			first, rate, version, mono, samplesPerFrame = data[offset:offset+length], frameRate, v, frameMono, frameSamples
		} else if rate != frameRate || version != v || mono != frameMono {
			return 0, false
		}
		count++
		offset += length
	}
	if count < 2 {
		return 0, false
	}
	samples := int64(count) * int64(samplesPerFrame)
	metadata := 4
	if first[1]&1 == 0 {
		metadata += 2
	}
	if version == 3 {
		if mono == 1 {
			metadata += 17
		} else {
			metadata += 32
		}
	} else if mono == 1 {
		metadata += 9
	} else {
		metadata += 17
	}
	if metadata+8 <= len(first) && (string(first[metadata:metadata+4]) == "Xing" || string(first[metadata:metadata+4]) == "Info") {
		flags := binary.BigEndian.Uint32(first[metadata+4 : metadata+8])
		if flags & ^uint32(15) != 0 {
			return 0, false
		}
		position := metadata + 8
		for bit, size := range []int{4, 4, 100, 4} {
			if flags&(1<<bit) == 0 {
				continue
			}
			if position+size > len(first) {
				return 0, false
			}
			if bit == 0 {
				declared := int(binary.BigEndian.Uint32(first[position : position+4]))
				if declared != count-1 && declared != count {
					return 0, false
				}
			}
			if bit == 1 {
				declared := int64(binary.BigEndian.Uint32(first[position : position+4]))
				if declared != int64(end-start) && declared != int64(end-start-len(first)) {
					return 0, false
				}
			}
			position += size
		}
		samples -= int64(samplesPerFrame)
		if position+24 <= len(first) && (string(first[position:position+4]) == "LAME" || string(first[position:position+4]) == "Lavc" || string(first[position:position+4]) == "Lavf") {
			delay := int64(first[position+21])<<4 | int64(first[position+22])>>4
			padding := int64(first[position+22]&15)<<8 | int64(first[position+23])
			if delay+padding >= samples {
				return 0, false
			}
			samples -= delay + padding
		}
	}
	duration := (samples*1000 + int64(rate)/2) / int64(rate)
	return duration, duration > 0
}

func canvasImportObject(raw json.RawMessage) (map[string]any, error) {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	var value map[string]any
	if err := decoder.Decode(&value); err != nil || value == nil {
		return nil, canvasImportInvalid("导入文档无效")
	}
	return value, nil
}

func canvasImportEmpty(value any) bool {
	switch item := value.(type) {
	case string:
		return item == ""
	case []any:
		return len(item) == 0
	case map[string]any:
		return len(item) == 0
	default:
		return value == nil
	}
}

func validateCanvasImportDrawing(drawing CanvasImportDrawing, prepared *canvasImportPrepared) error {
	if drawing.DrawingID == "" || drawing.Revision < 1 || drawing.PageCount != 1 || drawing.ShapeCount < 0 {
		return canvasImportInvalid("绘图文档无效")
	}
	snapshot, err := canvasImportObject(drawing.Snapshot)
	if err != nil {
		return err
	}
	elements, ok := snapshot["elements"].([]any)
	if !ok {
		return canvasImportInvalid("绘图快照无效")
	}
	files, _ := snapshot["files"].(map[string]any)
	if _, err := remapCanvasImportValue(snapshot, canvasImportReferences{assets: map[string]string{}, files: map[string]string{}, drawings: map[string]string{}, used: map[string]bool{}}); err != nil {
		return canvasImportInvalid("绘图快照包含不支持的外部引用")
	}
	count := 0
	for _, value := range elements {
		element, ok := value.(map[string]any)
		if !ok {
			return canvasImportInvalid("绘图图形无效")
		}
		if value, exists := element["isDeleted"]; exists {
			deleted, ok := value.(bool)
			if !ok {
				return canvasImportInvalid("绘图删除状态无效")
			}
			if deleted {
				continue
			}
		}
		kind, _ := element["type"].(string)
		switch kind {
		case "rectangle", "ellipse", "diamond", "line", "arrow", "freedraw", "text", "image":
		default:
			return canvasImportInvalid("绘图含当前不支持的图形")
		}
		count++
		if kind != "image" {
			continue
		}
		if status, exists := element["status"]; exists && status != "saved" {
			return canvasImportInvalid("绘图图片尚未就绪")
		}
		id, _ := element["fileId"].(string)
		file, _ := files[id].(map[string]any)
		dataURL, _ := file["dataURL"].(string)
		if !strings.HasPrefix(dataURL, "data:image/png;base64,") {
			return canvasImportInvalid("暂仅支持绘图中嵌入的 PNG 图片")
		}
		data, err := base64.StdEncoding.DecodeString(strings.TrimPrefix(dataURL, "data:image/png;base64,"))
		if err != nil || len(data) == 0 || len(data) > 4<<20 {
			return canvasImportInvalid("绘图嵌入图片无效")
		}
		config, err := png.DecodeConfig(bytes.NewReader(data))
		if err != nil || int64(config.Width)*int64(config.Height) > 16_000_000 {
			return canvasImportInvalid("绘图嵌入图片无效")
		}
		if _, err := png.Decode(bytes.NewReader(data)); err != nil {
			return canvasImportInvalid("绘图嵌入图片内容不完整")
		}
	}
	if count != drawing.ShapeCount {
		return canvasImportInvalid("绘图摘要与快照不一致")
	}
	if count > 0 && (drawing.PreviewKey == "" || drawing.Render == nil) {
		return canvasImportInvalid("非空绘图缺少预览或生成图")
	}
	if drawing.PreviewKey != "" {
		index, ok := prepared.fileKeys[drawing.PreviewKey]
		if !ok || prepared.files[index].MimeType != "image/png" {
			return canvasImportInvalid("绘图预览文件缺失或格式无效")
		}
	}
	if drawing.Render != nil {
		index, ok := prepared.fileKeys[drawing.Render.Key]
		if !ok || prepared.files[index].MimeType != "image/png" || drawing.Render.PageID == "" || drawing.Render.MimeType != "image/png" || drawing.Render.Background != "white" || drawing.Render.Width != prepared.files[index].Width || drawing.Render.Height != prepared.files[index].Height {
			return canvasImportInvalid("绘图生成图无效")
		}
	}
	return nil
}

type canvasImportReferences struct {
	assets   map[string]string
	files    map[string]string
	drawings map[string]string
	used     map[string]bool
}

func remapCanvasImportValue(value any, refs canvasImportReferences) (any, error) {
	switch item := value.(type) {
	case []any:
		for index, child := range item {
			next, err := remapCanvasImportValue(child, refs)
			if err != nil {
				return nil, err
			}
			item[index] = next
		}
		return item, nil
	case map[string]any:
		for key, child := range item {
			lower := strings.ToLower(key)
			if (strings.Contains(lower, "token") || strings.Contains(lower, "secret") || strings.Contains(lower, "password") || lower == "apikey" || lower == "authorization") && !canvasImportEmpty(child) {
				return nil, canvasImportInvalid("归档含不可导入的认证信息")
			}
			if (strings.Contains(lower, "asset") && (strings.HasSuffix(lower, "id") || strings.HasSuffix(lower, "ids")) && key != "assetId") || (strings.Contains(lower, "resource") && (strings.HasSuffix(lower, "id") || strings.HasSuffix(lower, "ids"))) || lower == "drawingids" || lower == "canvasids" || lower == "taskid" || lower == "operationid" || lower == "canvasid" || lower == "projectid" || lower == "workspaceprojectid" || lower == "folderid" || lower == "userid" || lower == "memberid" || lower == "teamid" {
				if !canvasImportEmpty(child) {
					return nil, canvasImportInvalid("归档含暂不支持的关联身份")
				}
			}
			if key == "assetId" || key == "storageKey" || key == "drawingId" {
				if canvasImportEmpty(child) {
					continue
				}
				source, ok := child.(string)
				if !ok {
					return nil, canvasImportInvalid("归档引用无效")
				}
				var target string
				switch key {
				case "assetId":
					target = refs.assets[source]
				case "storageKey":
					target = refs.files[source]
					refs.used[source] = target != ""
				case "drawingId":
					target = refs.drawings[source]
				}
				if target == "" {
					return nil, canvasImportInvalid("归档引用缺少对应内容")
				}
				item[key] = target
				continue
			}
			next, err := remapCanvasImportValue(child, refs)
			if err != nil {
				return nil, err
			}
			item[key] = next
		}
		return item, nil
	case string:
		if strings.HasPrefix(item, "blob:") || strings.HasPrefix(item, "http://") || strings.HasPrefix(item, "https://") {
			return nil, canvasImportInvalid("归档含暂不支持的外部地址")
		}
		if strings.HasPrefix(item, "/api/team/resources/") || strings.HasPrefix(item, "/api/resources/") {
			parsed, err := url.Parse(item)
			if err != nil || parsed.RawQuery != "" || parsed.Fragment != "" || !strings.HasSuffix(parsed.Path, "/file") {
				return nil, canvasImportInvalid("团队资源地址无效")
			}
			prefix := "/api/resources/"
			if strings.HasPrefix(item, "/api/team/resources/") {
				prefix = "/api/team/resources/"
			}
			id := strings.TrimSuffix(strings.TrimPrefix(parsed.Path, prefix), "/file")
			id, err = url.PathUnescape(id)
			if err != nil || strings.Contains(id, "/") {
				return nil, canvasImportInvalid("团队资源地址无效")
			}
			key := "resource:" + id
			target := refs.files[key]
			if target == "" {
				return nil, canvasImportInvalid("团队资源文件缺失")
			}
			refs.used[key] = true
			return "/api/team/resources/" + url.PathEscape(strings.TrimPrefix(target, "resource:")) + "/file", nil
		}
		if strings.HasPrefix(item, "resource:") {
			target := refs.files[item]
			if target == "" {
				return nil, canvasImportInvalid("团队资源文件缺失")
			}
			refs.used[item] = true
			return target, nil
		}
		if strings.HasPrefix(item, "/api/") || strings.Contains(item, "asset://") || strings.Contains(item, "resource:") {
			return nil, canvasImportInvalid("归档包含不支持的资源引用")
		}
		missing := false
		item = canvasImportMentionPattern.ReplaceAllStringFunc(item, func(token string) string {
			match := canvasImportMentionPattern.FindStringSubmatch(token)
			id := refs.assets[match[1]]
			if id == "" {
				missing = true
				return token
			}
			return "@[asset:" + id + "]"
		})
		if missing || strings.Contains(canvasImportMentionPattern.ReplaceAllString(item, ""), "@[asset:") {
			return nil, canvasImportInvalid("素材引用缺少对应文档")
		}
		return item, nil
	default:
		return value, nil
	}
}

func canvasImportUniqueJSON(raw []byte) bool {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.UseNumber()
	if err := canvasImportJSONValue(decoder, 0); err != nil {
		return false
	}
	_, err := decoder.Token()
	return errors.Is(err, io.EOF)
}

func canvasImportDecimalIdentity(source string) string {
	match := canvasImportNumberPattern.FindStringSubmatch(source)
	if match == nil {
		return "invalid"
	}
	digits := strings.TrimLeft(match[2]+match[3], "0")
	if digits == "" {
		return "0"
	}
	exponent := 0
	if match[4] != "" {
		value, err := strconv.Atoi(match[4])
		if err != nil {
			return "invalid"
		}
		exponent = value
	}
	exponent -= len(match[3])
	for strings.HasSuffix(digits, "0") {
		digits = strings.TrimSuffix(digits, "0")
		exponent++
	}
	return match[1] + digits + "e" + strconv.Itoa(exponent)
}

func canvasImportJSONValue(decoder *json.Decoder, depth int) error {
	if depth > 128 {
		return fmt.Errorf("JSON nesting is too deep")
	}
	token, err := decoder.Token()
	if err != nil {
		return err
	}
	if number, ok := token.(json.Number); ok {
		value, err := strconv.ParseFloat(string(number), 64)
		if err != nil || math.IsInf(value, 0) || math.IsNaN(value) || (math.Trunc(value) == value && math.Abs(value) > 9007199254740991) || canvasImportDecimalIdentity(string(number)) != canvasImportDecimalIdentity(strconv.FormatFloat(value, 'g', -1, 64)) {
			return fmt.Errorf("number loses precision")
		}
	}
	delimiter, ok := token.(json.Delim)
	if !ok {
		return nil
	}
	switch delimiter {
	case '{':
		seen := map[string]bool{}
		for decoder.More() {
			key, err := decoder.Token()
			if err != nil {
				return err
			}
			name, ok := key.(string)
			if !ok || seen[strings.ToLower(name)] {
				return fmt.Errorf("duplicate key")
			}
			seen[strings.ToLower(name)] = true
			if err := canvasImportJSONValue(decoder, depth+1); err != nil {
				return err
			}
		}
	case '[':
		for decoder.More() {
			if err := canvasImportJSONValue(decoder, depth+1); err != nil {
				return err
			}
		}
	default:
		return fmt.Errorf("invalid JSON")
	}
	_, err = decoder.Token()
	return err
}

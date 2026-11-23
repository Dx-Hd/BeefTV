package team

import (
	"context"
	"errors"

	"infinite-canvas/backend/internal/asset"
	"infinite-canvas/backend/internal/mediainspect"
)

func validateCanvasImportVideo(data []byte, mime string) (asset.CanvasImportFile, error) {
	facts, err := mediainspect.InspectVideo(context.Background(), data, mime, 4<<20, 10*60*1000)
	if err != nil {
		if errors.Is(err, mediainspect.ErrVideoToolsUnavailable) {
			return asset.CanvasImportFile{}, canvasImportInvalid(err.Error())
		}
		return asset.CanvasImportFile{}, canvasImportInvalid("视频格式、内容或时长无效")
	}
	return asset.CanvasImportFile{
		Kind: "video", MimeType: mime, Data: data, Width: facts.Width, Height: facts.Height,
		DurationMs: (facts.DurationMicros + 500) / 1000, HasAudio: facts.HasAudio,
	}, nil
}

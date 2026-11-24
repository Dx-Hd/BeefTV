package generation

import (
	"strings"

	"infinite-canvas/backend/internal/model"
)

func teamDirectVideoPath(protocol model.ChannelInterfaceType) string {
	switch protocol {
	case model.ChannelInterfaceNewAPIChannel2:
		return "/v1/video/generations"
	case model.ChannelInterfaceNewAPIVideo, model.ChannelInterfaceNewAPIVideoReferences:
		return "/v1/videos"
	default:
		return ""
	}
}

func IsTeamDirectVideoPath(path string) bool {
	return strings.HasSuffix(path, "/video/generations") || strings.HasSuffix(path, "/videos")
}

func TeamDirectProtocolSupported(kind string, protocol model.ChannelInterfaceType) bool {
	switch kind {
	case "image":
		return protocol == model.ChannelInterfaceOpenAIImage
	case "video":
		return teamDirectVideoPath(protocol) != ""
	case "audio":
		return protocol == model.ChannelInterfaceOpenAIAudio
	default:
		return false
	}
}

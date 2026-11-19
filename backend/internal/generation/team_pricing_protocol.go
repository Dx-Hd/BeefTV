package generation

import "infinite-canvas/backend/internal/model"

func TeamDirectProtocolSupported(kind string, protocol model.ChannelInterfaceType) bool {
	switch kind {
	case "image":
		return protocol == model.ChannelInterfaceOpenAIImage
	case "video":
		return protocol == model.ChannelInterfaceNewAPIChannel2
	case "audio":
		return protocol == model.ChannelInterfaceOpenAIAudio
	default:
		return false
	}
}

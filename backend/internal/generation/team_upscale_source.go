package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"hash/crc32"
	"image"
	"image/jpeg"
	"image/png"
	"io"
	"strings"

	"infinite-canvas/backend/internal/mediainspect"

	"golang.org/x/image/webp"
)

var ErrTeamUpscaleSource = errors.New("团队超分素材格式、内容或时长无效")

func teamUpscaleSourceMIME(mime string) bool {
	return mime == "image/png" || mime == "image/jpeg" || mime == "image/webp"
}

func teamUpscaleVideoMIME(mime string) bool {
	return mime == "video/mp4" || mime == "video/webm"
}

var teamUpscaleSourceSlots = make(chan struct{}, 1)

type TeamUpscaleSourceFacts struct {
	Width      int64
	Height     int64
	DurationMs int64
	Size       int64
	SHA256     string
	MIME       string
}

func InspectTeamUpscaleSource(ctx context.Context, kind, mime string, source io.Reader) (TeamUpscaleSourceFacts, error) {
	var facts TeamUpscaleSourceFacts
	mime = strings.ToLower(strings.TrimSpace(mime))
	if source == nil || (kind != "image" || !teamUpscaleSourceMIME(mime)) && (kind != "video" || !teamUpscaleVideoMIME(mime)) {
		return facts, ErrTeamUpscaleSource
	}
	select {
	case teamUpscaleSourceSlots <- struct{}{}:
		defer func() { <-teamUpscaleSourceSlots }()
	case <-ctx.Done():
		return facts, ctx.Err()
	}
	maxBytes := 16 << 20
	if kind == "video" {
		maxBytes = 64 << 20
	}
	data, err := io.ReadAll(io.LimitReader(teamImageContextReader{ctx: ctx, r: source}, int64(maxBytes)+1))
	if err != nil {
		return facts, err
	}
	if len(data) == 0 || len(data) > maxBytes {
		return facts, ErrTeamUpscaleSource
	}
	if kind == "video" {
		video, inspectErr := mediainspect.InspectVideo(ctx, data, mime, maxBytes, 5*60*1000)
		if inspectErr != nil {
			if ctx.Err() != nil {
				return facts, ctx.Err()
			}
			if errors.Is(inspectErr, mediainspect.ErrVideoToolsUnavailable) {
				return facts, inspectErr
			}
			return facts, ErrTeamUpscaleSource
		}
		digest := sha256.Sum256(data)
		return TeamUpscaleSourceFacts{Width: int64(video.Width), Height: int64(video.Height), DurationMs: (video.DurationMicros + 999) / 1000, Size: int64(len(data)), SHA256: hex.EncodeToString(digest[:]), MIME: mime}, nil
	}
	var config image.Config
	var decoded image.Image
	switch mime {
	case "image/png":
		if !teamUpscaleStaticPNG(data) {
			return facts, ErrTeamUpscaleSource
		}
		config, err = png.DecodeConfig(bytes.NewReader(data))
	case "image/jpeg":
		if !teamUpscaleStaticJPEG(data) {
			return facts, ErrTeamUpscaleSource
		}
		config, err = jpeg.DecodeConfig(bytes.NewReader(data))
	case "image/webp":
		if !teamUpscaleStaticWebP(data) {
			return facts, ErrTeamUpscaleSource
		}
		config, err = webp.DecodeConfig(bytes.NewReader(data))
	}
	if err != nil || config.Width <= 0 || config.Height <= 0 || config.Width > 4096 || config.Height > 4096 || int64(config.Width)*int64(config.Height) > 16<<20 {
		return facts, ErrTeamUpscaleSource
	}
	switch mime {
	case "image/png":
		decoded, err = png.Decode(bytes.NewReader(data))
	case "image/jpeg":
		decoded, err = jpeg.Decode(bytes.NewReader(data))
	case "image/webp":
		decoded, err = webp.Decode(bytes.NewReader(data))
	}
	if err != nil || decoded.Bounds().Dx() != config.Width || decoded.Bounds().Dy() != config.Height {
		return facts, ErrTeamUpscaleSource
	}
	if err := ctx.Err(); err != nil {
		return facts, err
	}
	digest := sha256.Sum256(data)
	return TeamUpscaleSourceFacts{Width: int64(config.Width), Height: int64(config.Height), Size: int64(len(data)), SHA256: hex.EncodeToString(digest[:]), MIME: mime}, nil
}

func teamUpscaleStaticPNG(data []byte) bool {
	if len(data) < 8 || !bytes.Equal(data[:8], []byte("\x89PNG\r\n\x1a\n")) {
		return false
	}
	seenHeader, seenData, finishedData, seenPalette, seenTransparency := false, false, false, false, false
	for offset := 8; offset <= len(data)-12; {
		length := uint64(binary.BigEndian.Uint32(data[offset : offset+4]))
		end := uint64(offset) + 12 + length
		if end > uint64(len(data)) {
			return false
		}
		kind := string(data[offset+4 : offset+8])
		bodyEnd := offset + 8 + int(length)
		if crc32.ChecksumIEEE(data[offset+4:bodyEnd]) != binary.BigEndian.Uint32(data[bodyEnd:bodyEnd+4]) {
			return false
		}
		switch kind {
		case "IHDR":
			if seenHeader || offset != 8 || length != 13 {
				return false
			}
			seenHeader = true
		case "PLTE":
			if !seenHeader || seenPalette || seenData || length == 0 || length > 768 || length%3 != 0 {
				return false
			}
			seenPalette = true
		case "tRNS":
			if !seenHeader || seenTransparency || seenData {
				return false
			}
			seenTransparency = true
		case "IDAT":
			if !seenHeader || finishedData {
				return false
			}
			seenData = true
		case "IEND":
			return seenHeader && seenData && length == 0 && end == uint64(len(data))
		default:
			return false
		}
		if seenData && kind != "IDAT" {
			finishedData = true
		}
		offset = int(end)
	}
	return false
}

func teamUpscaleStaticJPEG(data []byte) bool {
	if len(data) < 4 || data[0] != 0xff || data[1] != 0xd8 {
		return false
	}
	var components [256]bool
	frame, scan, count := false, false, 0
	for offset := 2; offset < len(data); {
		if data[offset] != 0xff {
			return false
		}
		for offset < len(data) && data[offset] == 0xff {
			offset++
		}
		if offset >= len(data) {
			return false
		}
		marker := data[offset]
		offset++
		if marker == 0xd9 {
			return frame && scan && offset == len(data)
		}
		if scan || offset+2 > len(data) {
			return false
		}
		length := int(binary.BigEndian.Uint16(data[offset : offset+2]))
		if length < 2 || length > len(data)-offset {
			return false
		}
		body := data[offset+2 : offset+length]
		offset += length
		switch {
		case marker == 0xc0:
			if frame || len(body) < 6 || body[0] != 8 {
				return false
			}
			count = int(body[5])
			if (count != 1 && count != 3 && count != 4) || len(body) != 6+3*count {
				return false
			}
			for index := 0; index < count; index++ {
				id := body[6+3*index]
				if components[id] {
					return false
				}
				components[id] = true
			}
			frame = true
		case marker == 0xda:
			if !frame || len(body) != 4+2*count || int(body[0]) != count || body[len(body)-3] != 0 || body[len(body)-2] != 63 || body[len(body)-1] != 0 {
				return false
			}
			var used [256]bool
			for index := 0; index < count; index++ {
				id := body[1+2*index]
				if !components[id] || used[id] {
					return false
				}
				used[id] = true
			}
			scan = true
			for offset < len(data) {
				if data[offset] != 0xff {
					offset++
					continue
				}
				start := offset
				offset++
				if offset == len(data) {
					return false
				}
				if data[offset] == 0 {
					offset++
					continue
				}
				for offset < len(data) && data[offset] == 0xff {
					offset++
				}
				if offset == len(data) {
					return false
				}
				if data[offset] >= 0xd0 && data[offset] <= 0xd7 {
					offset++
					continue
				}
				offset = start
				break
			}
		case marker == 0xc4 || marker == 0xdb || marker == 0xdd || marker == 0xfe || marker >= 0xe0 && marker <= 0xef:
		default:
			return false
		}
	}
	return false
}

func teamUpscaleWebPDimensions(kind string, body []byte) (int, int, bool) {
	switch kind {
	case "VP8 ":
		if len(body) < 10 || body[0]&1 != 0 || !bytes.Equal(body[3:6], []byte{0x9d, 0x01, 0x2a}) {
			return 0, 0, false
		}
		width := int(binary.LittleEndian.Uint16(body[6:8]) & 0x3fff)
		height := int(binary.LittleEndian.Uint16(body[8:10]) & 0x3fff)
		return width, height, width > 0 && height > 0
	case "VP8L":
		if len(body) < 5 || body[0] != 0x2f || body[4]&0xe0 != 0 {
			return 0, 0, false
		}
		bits := binary.LittleEndian.Uint32(body[1:5])
		return int(bits&0x3fff) + 1, int((bits>>14)&0x3fff) + 1, true
	default:
		return 0, 0, false
	}
}

func teamUpscaleStaticWebP(data []byte) bool {
	if len(data) < 20 || string(data[:4]) != "RIFF" || string(data[8:12]) != "WEBP" || uint64(binary.LittleEndian.Uint32(data[4:8]))+8 != uint64(len(data)) {
		return false
	}
	var extended, imageSeen, alpha, profile, exif, xmp bool
	var flags byte
	var canvasWidth, canvasHeight, chunks int
	for offset := 12; offset < len(data); {
		chunks++
		if chunks > 256 || len(data)-offset < 8 {
			return false
		}
		kind := string(data[offset : offset+4])
		length := uint64(binary.LittleEndian.Uint32(data[offset+4 : offset+8]))
		start := uint64(offset) + 8
		end := start + length
		next := end + length%2
		if next > uint64(len(data)) || (length%2 != 0 && data[int(end)] != 0) {
			return false
		}
		body := data[int(start):int(end)]
		offset = int(next)
		switch kind {
		case "VP8X":
			if chunks != 1 || len(body) != 10 || body[0]&0xc3 != 0 || body[1] != 0 || body[2] != 0 || body[3] != 0 {
				return false
			}
			extended, flags = true, body[0]
			canvasWidth = 1 + int(body[4]) + int(body[5])<<8 + int(body[6])<<16
			canvasHeight = 1 + int(body[7]) + int(body[8])<<8 + int(body[9])<<16
			if canvasWidth > 4096 || canvasHeight > 4096 || int64(canvasWidth)*int64(canvasHeight) > 16<<20 {
				return false
			}
		case "ICCP":
			if !extended || flags&0x20 == 0 || profile || alpha || imageSeen || len(body) == 0 {
				return false
			}
			profile = true
		case "ALPH":
			if !extended || flags&0x10 == 0 || alpha || imageSeen || len(body) < 2 || body[0]&0xc0 != 0 || body[0]&3 > 1 {
				return false
			}
			alpha = true
		case "VP8 ", "VP8L":
			if imageSeen || (!extended && chunks != 1) || (kind == "VP8L" && alpha) || (kind == "VP8 " && extended && (flags&0x10 != 0) != alpha) {
				return false
			}
			width, height, valid := teamUpscaleWebPDimensions(kind, body)
			if !valid || width > 4096 || height > 4096 || int64(width)*int64(height) > 16<<20 || (extended && (width != canvasWidth || height != canvasHeight)) {
				return false
			}
			imageSeen = true
		case "EXIF":
			if !extended || flags&0x08 == 0 || !imageSeen || exif || xmp || len(body) == 0 {
				return false
			}
			exif = true
		case "XMP ":
			if !extended || flags&0x04 == 0 || !imageSeen || xmp || len(body) == 0 {
				return false
			}
			xmp = true
		default:
			return false
		}
	}
	return imageSeen && (!extended || (flags&0x20 != 0) == profile && (flags&0x08 != 0) == exif && (flags&0x04 != 0) == xmp)
}

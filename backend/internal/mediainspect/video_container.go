package mediainspect

import (
	"encoding/binary"
	"math/bits"
)

// VideoContainerComplete checks declared container boundaries before decoding.
// Some demuxers report success after an input was cut short.
func VideoContainerComplete(data []byte, mime string) bool {
	switch mime {
	case "video/mp4":
		return canvasImportCompleteMP4(data)
	case "video/webm":
		return canvasImportCompleteWebM(data)
	default:
		return false
	}
}

func canvasImportCompleteMP4(data []byte) bool {
	var ftyp, moov, mdat bool
	for offset, count := 0, 0; offset < len(data); count++ {
		if count >= 100000 || len(data)-offset < 8 {
			return false
		}
		size := uint64(binary.BigEndian.Uint32(data[offset : offset+4]))
		kind := string(data[offset+4 : offset+8])
		header := uint64(8)
		if size == 1 {
			if len(data)-offset < 16 {
				return false
			}
			size = binary.BigEndian.Uint64(data[offset+8 : offset+16])
			header = 16
		}
		// A box extending to EOF makes a truncated object indistinguishable.
		if size == 0 || size < header || size > uint64(len(data)-offset) {
			return false
		}
		switch kind {
		case "ftyp":
			if ftyp || offset != 0 || size < header+8 {
				return false
			}
			ftyp = true
		case "moov":
			if moov || size == header {
				return false
			}
			moov = true
		case "mdat":
			if size == header {
				return false
			}
			mdat = true
		}
		offset += int(size)
	}
	return ftyp && moov && mdat
}

// canvasImportEBMLValue parses a complete EBML ID or size. Unknown-sized
// elements are rejected because their original end cannot be verified.
func canvasImportEBMLValue(data []byte, sizeValue bool) (uint64, int, bool) {
	if len(data) == 0 || data[0] == 0 {
		return 0, 0, false
	}
	length := bits.LeadingZeros8(data[0]) + 1
	if length > 8 || (!sizeValue && length > 4) || len(data) < length {
		return 0, 0, false
	}
	value := uint64(data[0])
	if sizeValue {
		value &= uint64(0xff >> length)
	}
	for _, b := range data[1:length] {
		value = value<<8 | uint64(b)
	}
	if sizeValue && value == (uint64(1)<<(7*length))-1 {
		return 0, 0, false
	}
	return value, length, true
}

func canvasImportEBMLElement(data []byte) (uint64, []byte, int, bool) {
	id, idLength, ok := canvasImportEBMLValue(data, false)
	if !ok {
		return 0, nil, 0, false
	}
	size, sizeLength, ok := canvasImportEBMLValue(data[idLength:], true)
	if !ok {
		return 0, nil, 0, false
	}
	start := idLength + sizeLength
	if size > uint64(len(data)-start) {
		return 0, nil, 0, false
	}
	end := start + int(size)
	return id, data[start:end], end, true
}

func canvasImportCompleteWebM(data []byte) bool {
	id, header, consumed, ok := canvasImportEBMLElement(data)
	if !ok || id != 0x1a45dfa3 {
		return false
	}
	var webm bool
	for count := 0; len(header) > 0; count++ {
		if count >= 1000 {
			return false
		}
		id, body, length, valid := canvasImportEBMLElement(header)
		if !valid {
			return false
		}
		if id == 0x4282 {
			if webm || string(body) != "webm" {
				return false
			}
			webm = true
		}
		header = header[length:]
	}
	if !webm || consumed == len(data) {
		return false
	}
	id, segment, length, ok := canvasImportEBMLElement(data[consumed:])
	if !ok || id != 0x18538067 || consumed+length != len(data) {
		return false
	}
	var cluster bool
	for count := 0; len(segment) > 0; count++ {
		if count >= 100000 {
			return false
		}
		id, body, length, valid := canvasImportEBMLElement(segment)
		if !valid {
			return false
		}
		if id == 0x1f43b675 {
			if len(body) == 0 {
				return false
			}
			cluster = true
		}
		segment = segment[length:]
	}
	return cluster
}

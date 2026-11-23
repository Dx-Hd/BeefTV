package emotion

import (
	"bytes"
	"encoding/binary"
	"image"
)

// jpegOrientation reads EXIF without trusting offsets or unbounded IFD counts.
// A malformed EXIF block fails closed instead of applying geometry to the wrong pixels.
func jpegOrientation(data []byte) (int, error) {
	if len(data) < 2 || data[0] != 0xff || data[1] != 0xd8 {
		return 1, nil
	}
	orientation := 1
	found := false
	for at := 2; at < len(data); {
		if data[at] != 0xff {
			return 0, ErrInvalidImage
		}
		for at < len(data) && data[at] == 0xff {
			at++
		}
		if at >= len(data) {
			return 0, ErrInvalidImage
		}
		marker := data[at]
		at++
		if marker == 0xda || marker == 0xd9 {
			break
		}
		if marker == 0x01 || marker >= 0xd0 && marker <= 0xd7 {
			continue
		}
		if at+2 > len(data) {
			return 0, ErrInvalidImage
		}
		size := int(binary.BigEndian.Uint16(data[at:]))
		if size < 2 || size > len(data)-at {
			return 0, ErrInvalidImage
		}
		segment := data[at+2 : at+size]
		at += size
		if marker != 0xe1 || !bytes.HasPrefix(segment, []byte("Exif\x00\x00")) {
			continue
		}
		tiff := segment[6:]
		if len(tiff) < 8 {
			return 0, ErrInvalidImage
		}
		var order binary.ByteOrder
		switch string(tiff[:2]) {
		case "II":
			order = binary.LittleEndian
		case "MM":
			order = binary.BigEndian
		default:
			return 0, ErrInvalidImage
		}
		if order.Uint16(tiff[2:4]) != 42 {
			return 0, ErrInvalidImage
		}
		offset := uint64(order.Uint32(tiff[4:8]))
		if offset+2 > uint64(len(tiff)) {
			return 0, ErrInvalidImage
		}
		count := uint64(order.Uint16(tiff[offset : offset+2]))
		start := offset + 2
		if count > (uint64(len(tiff))-start)/12 {
			return 0, ErrInvalidImage
		}
		for i := uint64(0); i < count; i++ {
			entry := tiff[start+i*12 : start+(i+1)*12]
			if order.Uint16(entry[:2]) != 0x0112 {
				continue
			}
			if order.Uint16(entry[2:4]) != 3 || order.Uint32(entry[4:8]) != 1 {
				return 0, ErrInvalidImage
			}
			value := int(order.Uint16(entry[8:10]))
			if value < 1 || value > 8 || found && value != orientation {
				return 0, ErrInvalidImage
			}
			orientation, found = value, true
		}
	}
	return orientation, nil
}

func orientImage(source image.Image, orientation int) image.Image {
	if orientation == 1 {
		return source
	}
	bounds := source.Bounds()
	width, height := bounds.Dx(), bounds.Dy()
	outWidth, outHeight := width, height
	if orientation >= 5 {
		outWidth, outHeight = height, width
	}
	out := image.NewNRGBA(image.Rect(0, 0, outWidth, outHeight))
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			dx, dy := x, y
			switch orientation {
			case 2:
				dx = width - 1 - x
			case 3:
				dx, dy = width-1-x, height-1-y
			case 4:
				dy = height - 1 - y
			case 5:
				dx, dy = y, x
			case 6:
				dx, dy = height-1-y, x
			case 7:
				dx, dy = height-1-y, width-1-x
			case 8:
				dx, dy = y, width-1-x
			}
			out.Set(dx, dy, source.At(bounds.Min.X+x, bounds.Min.Y+y))
		}
	}
	return out
}

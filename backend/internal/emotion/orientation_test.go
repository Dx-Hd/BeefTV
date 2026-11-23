package emotion

import (
	"bytes"
	"encoding/binary"
	"image"
	"image/color"
	"image/jpeg"
	"testing"
)

func TestJPEGExifOrientationAffectsSourceGeometry(t *testing.T) {
	picture := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	picture.SetNRGBA(0, 0, color.NRGBA{R: 255, A: 255})
	var raw bytes.Buffer
	if err := jpeg.Encode(&raw, picture, nil); err != nil {
		t.Fatal(err)
	}
	tiff := []byte{'I', 'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0}
	exif := append([]byte("Exif\x00\x00"), tiff...)
	segment := []byte{0xff, 0xe1, 0, 0}
	binary.BigEndian.PutUint16(segment[2:], uint16(len(exif)+2))
	oriented := append(append(append([]byte(nil), raw.Bytes()[:2]...), segment...), exif...)
	oriented = append(oriented, raw.Bytes()[2:]...)
	width, height, _, err := InspectSource(oriented)
	if err != nil || width != 2 || height != 3 {
		t.Fatalf("orientation 6 size %dx%d: %v", width, height, err)
	}
	if _, err := jpegOrientation(oriented[:18]); err == nil {
		t.Fatal("truncated EXIF accepted")
	}
}

func TestOrientImageMapsMirroredAndRotatedPixels(t *testing.T) {
	source := image.NewNRGBA(image.Rect(0, 0, 3, 2))
	for y := 0; y < 2; y++ {
		for x := 0; x < 3; x++ {
			source.SetNRGBA(x, y, color.NRGBA{R: uint8(1 + x + 3*y), A: 255})
		}
	}
	tests := []struct {
		orientation, width, height int
		pixels                     []uint8
	}{
		{1, 3, 2, []uint8{1, 2, 3, 4, 5, 6}}, {2, 3, 2, []uint8{3, 2, 1, 6, 5, 4}},
		{3, 3, 2, []uint8{6, 5, 4, 3, 2, 1}}, {4, 3, 2, []uint8{4, 5, 6, 1, 2, 3}},
		{5, 2, 3, []uint8{1, 4, 2, 5, 3, 6}}, {6, 2, 3, []uint8{4, 1, 5, 2, 6, 3}},
		{7, 2, 3, []uint8{6, 3, 5, 2, 4, 1}}, {8, 2, 3, []uint8{3, 6, 2, 5, 1, 4}},
	}
	for _, tt := range tests {
		got := orientImage(source, tt.orientation)
		if got.Bounds().Dx() != tt.width || got.Bounds().Dy() != tt.height {
			t.Fatalf("orientation %d: wrong bounds %v", tt.orientation, got.Bounds())
		}
		for i, want := range tt.pixels {
			pixel := color.NRGBAModel.Convert(got.At(i%tt.width, i/tt.width)).(color.NRGBA)
			if pixel.R != want {
				t.Fatalf("orientation %d pixel %d: %d != %d", tt.orientation, i, pixel.R, want)
			}
		}
	}
}

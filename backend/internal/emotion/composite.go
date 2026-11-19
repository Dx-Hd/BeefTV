// Package emotion composites a generated facial edit onto its original image.
package emotion

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"image"
	"image/color"
	"image/draw"
	_ "image/gif"
	_ "image/jpeg"
	"image/png"
	"math"
	"strings"

	xdraw "golang.org/x/image/draw"
	_ "golang.org/x/image/webp"
)

const maxPixels = 16 * 1024 * 1024
const maxImageBytes = 64 << 20

var ErrInvalidImage = errors.New("表情编辑图片或区域无效")

// Rectangle uses the source image's absolute pixel coordinates.
type Rectangle struct {
	X      float64 `json:"x"`
	Y      float64 `json:"y"`
	Width  float64 `json:"width"`
	Height float64 `json:"height"`
}

type Spec struct {
	SourceResourceID string    `json:"sourceResourceId"`
	SourceSHA256     string    `json:"sourceSha256"`
	SourceBytes      int64     `json:"sourceBytes"`
	SourceWidth      int       `json:"sourceWidth"`
	SourceHeight     int       `json:"sourceHeight"`
	Region           Rectangle `json:"editRegion"`
	Face             Rectangle `json:"faceBox"`
}

func validSize(width, height int) bool {
	return width > 0 && height > 0 && width <= 8192 && height <= 8192 && int64(width)*int64(height) <= maxPixels
}

func finite(value float64) bool { return !math.IsNaN(value) && !math.IsInf(value, 0) }

// Validate rejects inconsistent geometry before a paid operation is admitted.
func (spec Spec) Validate() error {
	if spec.SourceResourceID == "" || spec.SourceResourceID != strings.TrimSpace(spec.SourceResourceID) || len(spec.SourceResourceID) > 80 || strings.ContainsAny(spec.SourceResourceID, "/\\\x00") || spec.SourceBytes <= 0 || spec.SourceBytes > maxImageBytes || len(spec.SourceSHA256) != 64 || spec.SourceSHA256 != strings.ToLower(spec.SourceSHA256) || !validSize(spec.SourceWidth, spec.SourceHeight) {
		return ErrInvalidImage
	}
	if _, err := hex.DecodeString(spec.SourceSHA256); err != nil {
		return ErrInvalidImage
	}
	for _, rect := range []Rectangle{spec.Region, spec.Face} {
		if !finite(rect.X) || !finite(rect.Y) || !finite(rect.Width) || !finite(rect.Height) || rect.X < 0 || rect.Y < 0 || rect.Width <= 0 || rect.Height <= 0 || rect.X+rect.Width > float64(spec.SourceWidth) || rect.Y+rect.Height > float64(spec.SourceHeight) {
			return ErrInvalidImage
		}
	}
	if math.Trunc(spec.Region.X) != spec.Region.X || math.Trunc(spec.Region.Y) != spec.Region.Y || math.Trunc(spec.Region.Width) != spec.Region.Width || math.Trunc(spec.Region.Height) != spec.Region.Height || spec.Face.X < spec.Region.X || spec.Face.Y < spec.Region.Y || spec.Face.X+spec.Face.Width > spec.Region.X+spec.Region.Width || spec.Face.Y+spec.Face.Height > spec.Region.Y+spec.Region.Height {
		return ErrInvalidImage
	}
	return nil
}

func decode(data []byte) (image.Image, error) {
	if len(data) == 0 || len(data) > maxImageBytes {
		return nil, ErrInvalidImage
	}
	config, _, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || !validSize(config.Width, config.Height) {
		return nil, ErrInvalidImage
	}
	decoded, _, err := image.Decode(bytes.NewReader(data))
	if err != nil || decoded.Bounds().Dx() != config.Width || decoded.Bounds().Dy() != config.Height {
		return nil, ErrInvalidImage
	}
	orientation, err := jpegOrientation(data)
	if err != nil {
		return nil, err
	}
	return orientImage(decoded, orientation), nil
}

// InspectSource derives the immutable image facts before the paid operation.
func InspectSource(data []byte) (width, height int, digest string, err error) {
	picture, err := decode(data)
	if err != nil {
		return 0, 0, "", err
	}
	sum := sha256.Sum256(data)
	return picture.Bounds().Dx(), picture.Bounds().Dy(), hex.EncodeToString(sum[:]), nil
}

func clamp(value, low, high float64) float64 { return math.Max(low, math.Min(high, value)) }

// Composite keeps the original outside a feathered face ellipse and matches
// edge colors in the same way as the canvas expression editor.
func Composite(sourceBytes, generatedBytes []byte, spec Spec) ([]byte, error) {
	if err := spec.Validate(); err != nil {
		return nil, err
	}
	digest := sha256.Sum256(sourceBytes)
	if int64(len(sourceBytes)) != spec.SourceBytes || hex.EncodeToString(digest[:]) != spec.SourceSHA256 {
		return nil, ErrInvalidImage
	}
	source, err := decode(sourceBytes)
	if err != nil || source.Bounds().Dx() != spec.SourceWidth || source.Bounds().Dy() != spec.SourceHeight {
		return nil, ErrInvalidImage
	}
	generated, err := decode(generatedBytes)
	if err != nil {
		return nil, err
	}
	original := image.NewNRGBA(image.Rect(0, 0, spec.SourceWidth, spec.SourceHeight))
	draw.Draw(original, original.Bounds(), source, source.Bounds().Min, draw.Src)
	width, height := int(spec.Region.Width), int(spec.Region.Height)
	resized := image.NewNRGBA(image.Rect(0, 0, width, height))
	xdraw.CatmullRom.Scale(resized, resized.Bounds(), generated, generated.Bounds(), draw.Src, nil)
	centerX := spec.Face.X - spec.Region.X + spec.Face.Width/2
	centerY := spec.Face.Y - spec.Region.Y - spec.Face.Height*0.28 + spec.Face.Height*1.48/2
	radiusX := math.Max(1, spec.Face.Width*1.44/2)
	radiusY := math.Max(1, spec.Face.Height*1.48/2)
	distance := func(x, y int) float64 {
		dx := (float64(x) + 0.5 - centerX) / radiusX
		dy := (float64(y) + 0.5 - centerY) / radiusY
		return math.Hypot(dx, dy)
	}
	var sourceSum, generatedSum [3]float64
	count := 0
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			d := distance(x, y)
			if d < 0.72 || d > 0.96 {
				continue
			}
			s := original.NRGBAAt(int(spec.Region.X)+x, int(spec.Region.Y)+y)
			g := resized.NRGBAAt(x, y)
			for c, v := range [3]uint8{s.R, s.G, s.B} {
				sourceSum[c] += float64(v)
			}
			for c, v := range [3]uint8{g.R, g.G, g.B} {
				generatedSum[c] += float64(v)
			}
			count++
		}
	}
	gains := [3]float64{1, 1, 1}
	if count >= 32 {
		for channel := range gains {
			gains[channel] = clamp(sourceSum[channel]/math.Max(1, generatedSum[channel]), 0.78, 1.22)
		}
	}
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			d := distance(x, y)
			if d >= 1 {
				continue
			}
			alpha := 1.0
			if d > 0.7 {
				t := (d - 0.7) / 0.3
				alpha = 1 - t*t*(3-2*t)
			}
			sx, sy := int(spec.Region.X)+x, int(spec.Region.Y)+y
			s, g := original.NRGBAAt(sx, sy), resized.NRGBAAt(x, y)
			before, after := [3]uint8{s.R, s.G, s.B}, [3]uint8{g.R, g.G, g.B}
			var result [3]uint8
			for channel := range result {
				gain := 1 + (gains[channel]-1)*(0.42+(1-alpha)*0.58)
				corrected := clamp(float64(after[channel])*gain, 0, 255)
				result[channel] = uint8(math.Round(float64(before[channel])*(1-alpha) + corrected*alpha))
			}
			original.SetNRGBA(sx, sy, color.NRGBA{R: result[0], G: result[1], B: result[2], A: uint8(math.Round(float64(s.A)*(1-alpha) + float64(g.A)*alpha))})
		}
	}
	var output bytes.Buffer
	if err := png.Encode(&output, original); err != nil {
		return nil, err
	}
	return output.Bytes(), nil
}

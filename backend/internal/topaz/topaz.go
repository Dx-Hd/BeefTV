// Package topaz defines the canvas parameters for the official upscale gateway.
package topaz

import (
	_ "embed"
	"encoding/json"
	"errors"
	"math"
	"slices"
)

type Request struct {
	ResourceID          string  `json:"resourceId"`
	ChannelID           string  `json:"channelId"`
	Mode                string  `json:"mode"`
	Model               string  `json:"model"`
	Scale               float64 `json:"scale"`
	OutputFormat        string  `json:"outputFormat,omitempty"`
	EnhancementStrength string  `json:"enhancementStrength,omitempty"`
	ClientOperationID   string  `json:"clientOperationId,omitempty"`
	ProjectID           string  `json:"projectId,omitempty"`
	NodeID              string  `json:"nodeId,omitempty"`
}

type Mode struct {
	MediaType     string   `json:"mediaType"`
	Mode          string   `json:"mode"`
	Models        []string `json:"models"`
	Scales        []int    `json:"scales"`
	OutputFormats []string `json:"outputFormats"`
	FixedScale    int      `json:"fixedScale,omitempty"`
}

//go:embed modes.json
var modesJSON []byte

type definition struct {
	Mode
	ModelID string `json:"modelId"`
}

var catalog = func() []definition {
	var rows []definition
	if err := json.Unmarshal(modesJSON, &rows); err != nil {
		panic(err)
	}
	return rows
}()

func Modes() []Mode {
	modes := make([]Mode, 0, len(catalog))
	for _, row := range catalog {
		mode := row.Mode
		mode.Models = slices.Clone(mode.Models)
		mode.Scales = slices.Clone(mode.Scales)
		mode.OutputFormats = slices.Clone(mode.OutputFormats)
		modes = append(modes, mode)
	}
	return modes
}

func ModelID(name string) string {
	for _, row := range catalog {
		if slices.Contains(row.Models, name) {
			return row.ModelID
		}
	}
	return ""
}

func Validate(r Request, kind string) error {
	if r.ResourceID == "" || r.ChannelID != "beeftv" || math.IsNaN(r.Scale) || math.IsInf(r.Scale, 0) || r.Scale < 1 || r.Scale > 4 || r.Scale != math.Trunc(r.Scale) {
		return errors.New("请选择素材、官方算力及 1–4 倍整数倍率")
	}
	for _, mode := range Modes() {
		if mode.MediaType != kind || mode.Mode != r.Mode || mode.Models[0] != r.Model {
			continue
		}
		if r.OutputFormat != "" {
			found := false
			for _, format := range mode.OutputFormats {
				found = found || format == r.OutputFormat
			}
			if !found {
				return errors.New("输出格式不受支持")
			}
		}
		if r.EnhancementStrength != "" && r.EnhancementStrength != "low" {
			return errors.New("当前超分模型仅支持默认增强强度")
		}
		return nil
	}
	return errors.New("此素材的模式或模型不受支持")
}

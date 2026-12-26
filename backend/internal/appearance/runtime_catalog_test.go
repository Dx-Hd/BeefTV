package appearance

import (
	"bytes"
	"encoding/json"
	"flag"
	"os"
	"testing"
)

var updateRuntimeCatalog = flag.Bool("update-runtime-catalog", false, "导出供 Rust 使用的外观默认值和主题")

// 只导出不依赖工作区、文件和当前年份的固定参数，避免各后端的颜色或资源约定漂移。
func TestRuntimeAppearanceCatalog(t *testing.T) {
	data := struct {
		Settings Setting `json:"settings"`
		Logo     string  `json:"logo"`
		Video    string  `json:"video"`
		Poster   string  `json:"poster"`
	}{DefaultSetting(), DefaultLogoURL, DefaultVideoURL, DefaultPosterURL}
	var buf bytes.Buffer
	encoder := json.NewEncoder(&buf)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", "  ")
	if err := encoder.Encode(data); err != nil {
		t.Fatal(err)
	}
	const path = "runtime_catalog.json"
	if *updateRuntimeCatalog {
		if err := os.WriteFile(path, buf.Bytes(), 0644); err != nil {
			t.Fatal(err)
		}
	}
	existing, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(bytes.ReplaceAll(existing, []byte("\r\n"), []byte("\n")), buf.Bytes()) {
		t.Fatal("外观合同已变化，请运行 go test ./internal/appearance -run TestRuntimeAppearanceCatalog -args -update-runtime-catalog")
	}
}

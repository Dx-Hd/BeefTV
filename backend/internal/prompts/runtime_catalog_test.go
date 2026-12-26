package prompts

import (
	"bytes"
	"encoding/json"
	"flag"
	"os"
	"strings"
	"testing"
)

var updateRuntimeCatalog = flag.Bool("update-runtime-catalog", false, "导出供 Rust 使用的模板目录")

// 直接从运行中的模板定义导出。创作要求可编辑，固定输入和输出契约单独保留。
func TestRuntimePromptCatalog(t *testing.T) {
	type record struct {
		Definition PromptOperationDefinition `json:"definition"`
		Content    string                    `json:"content"`
		Protected  string                    `json:"protected"`
	}
	catalog := []record{}
	for _, d := range promptDefinitions() {
		vars := map[string]string{}
		for _, variable := range d.Variables {
			name := strings.TrimSuffix(strings.TrimPrefix(variable.Placeholder, "{{"), "}}")
			vars[name] = variable.Placeholder
		}
		// 部分受保护字段不允许在创作正文里编辑。
		for _, name := range []string{"剧情", "用户要求", "画布资产", "项目画风", "角色版本", "单镜头时长规则", "镜头数量规则", "校验错误", "原始输出", "项目名称", "章节名称", "章节正文", "角色名称", "角色设定", "用户故事", "用户想法"} {
			vars[name] = "{{" + name + "}}"
		}
		contract := strings.ReplaceAll(protectedPromptContext(d.Operation, vars), d.OutputContract, "{{受保护输出契约}}")
		catalog = append(catalog, record{d, d.DefaultContent, contract})
	}
	var buf bytes.Buffer
	encoder := json.NewEncoder(&buf)
	encoder.SetEscapeHTML(false)
	encoder.SetIndent("", "  ")
	if err := encoder.Encode(catalog); err != nil {
		t.Fatal(err)
	}
	const path = "runtime_catalog.json"
	if *updateRuntimeCatalog {
		if err := os.WriteFile(path, buf.Bytes(), 0644); err != nil {
			t.Fatal(err)
		}
	}
	actual, err := os.ReadFile(path)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(bytes.ReplaceAll(actual, []byte("\r\n"), []byte("\n")), buf.Bytes()) {
		t.Fatal("模板合同已更新，请执行 go test ./internal/prompts -run TestRuntimePromptCatalog -args -update-runtime-catalog")
	}
}

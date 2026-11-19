package bootstrap

import (
	"context"
	"net/http"
	"strings"
	"testing"
)

func TestServerRuntimePointRatesThroughBrowserOrigin(t *testing.T) {
	t.Setenv("BEEFTV_ALLOWED_ORIGINS", "http://127.0.0.1:3000")
	dir := t.TempDir()
	rt, err := Open(context.Background(), Config{Profile: ProfileServer, DataDir: dir, ListenAddr: "127.0.0.1:0", AutoMigrate: true})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	h := &desktopHarness{rt: rt, dataDir: dir, t: t}
	origin := "http://127.0.0.1:3000"
	read := h.call(requestOptions{method: http.MethodGet, path: "/settings/point-rates", origin: origin})
	if read.Code != http.StatusOK {
		t.Fatalf("read rates: %d %s", read.Code, read.Body.String())
	}
	body := `{"revision":0,"items":[{"modelKey":"channel::video","resolution":"480p","pointsPerSecond":13,"apiCostMicros":250000},{"modelKey":"channel::video","resolution":"720p","pointsPerSecond":27,"apiCostMicros":550000,"allowPortrait":true,"allowGenerateAudio":true,"allowImageReferences":true,"allowVideoReferences":true,"allowAudioReferences":true}]}`
	write := h.call(requestOptions{method: http.MethodPut, path: "/settings/point-rates", body: body, origin: origin})
	if write.Code != http.StatusOK {
		t.Fatalf("save rates: %d %s", write.Code, write.Body.String())
	}
	again := h.call(requestOptions{method: http.MethodGet, path: "/settings/point-rates", origin: origin})
	if again.Code != http.StatusOK || !strings.Contains(again.Body.String(), `"pointsPerSecond":27`) || !strings.Contains(again.Body.String(), `"allowPortrait":true`) || !strings.Contains(again.Body.String(), `"allowGenerateAudio":true`) || !strings.Contains(again.Body.String(), `"allowImageReferences":true`) || !strings.Contains(again.Body.String(), `"allowVideoReferences":true`) || !strings.Contains(again.Body.String(), `"allowAudioReferences":true`) {
		t.Fatalf("reload rates: %d %s", again.Code, again.Body.String())
	}
	estimate := h.call(requestOptions{method: http.MethodPost, path: "/points/estimate", body: `{"targets":[{"modelKey":"channel::video","kind":"video","parameters":{"size":"16:9","vquality":"480","seconds":"15"}},{"modelKey":"channel::video","kind":"video","parameters":{"size":"9:16","vquality":"720","seconds":"15"}}]}`, origin: origin})
	if estimate.Code != http.StatusOK || !strings.Contains(estimate.Body.String(), "195 积分") || !strings.Contains(estimate.Body.String(), "405 积分") {
		t.Fatalf("estimate: %d %s", estimate.Code, estimate.Body.String())
	}
	if strings.Contains(estimate.Body.String(), "apiCost") || strings.Contains(estimate.Body.String(), "550000") {
		t.Fatalf("estimate exposes API cost: %s", estimate.Body.String())
	}
	textRead := h.call(requestOptions{method: http.MethodGet, path: "/settings/text-point-rates", origin: origin})
	if textRead.Code != http.StatusOK || !strings.Contains(textRead.Body.String(), `"items":[]`) {
		t.Fatalf("text rates default: %d %s", textRead.Code, textRead.Body.String())
	}
	textBody := `{"revision":0,"items":[{"modelKey":"channel::text","pointsPerCall":12,"maxOutputTokens":2048}]}`
	textWrite := h.call(requestOptions{method: http.MethodPut, path: "/settings/text-point-rates", body: textBody, origin: origin})
	if textWrite.Code != http.StatusOK {
		t.Fatalf("save text rates: %d %s", textWrite.Code, textWrite.Body.String())
	}
	textAgain := h.call(requestOptions{method: http.MethodGet, path: "/settings/text-point-rates", origin: origin})
	if textAgain.Code != http.StatusOK || !strings.Contains(textAgain.Body.String(), `"pointsPerCall":12`) || !strings.Contains(textAgain.Body.String(), `"maxOutputTokens":2048`) {
		t.Fatalf("reload text rates: %d %s", textAgain.Code, textAgain.Body.String())
	}
}

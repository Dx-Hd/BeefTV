package main

import (
	"context"
	"encoding/json"
	"net/http"
	"net/url"
	"strconv"

	"infinite-canvas/backend/internal/bootstrap"
)

// Only the embedded asset server registers this endpoint. The renderer supplies
// rendered bytes; the native dialog owns the destination, including overwrite consent.
func (h desktopAssetHandler) saveVideo(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", http.MethodPost)
		http.Error(w, "需要提交成片", http.StatusMethodNotAllowed)
		return
	}
	id := r.Header.Get("X-BeefTV-Video-Save")
	if len(id) < 16 || len(id) > 64 || r.Header.Get("Sec-Fetch-Site") == "cross-site" {
		http.Error(w, "成片保存标识无效", http.StatusBadRequest)
		return
	}
	if r.URL.Path == "/__desktop/cancel-video-save" {
		if cancel, found := h.app.videoExports.Load(id); found {
			cancel.(context.CancelFunc)()
		}
		w.WriteHeader(http.StatusNoContent)
		return
	}
	size, err := strconv.ParseInt(r.Header.Get("X-BeefTV-Video-Size"), 10, 64)
	name, nameErr := url.PathUnescape(r.Header.Get("X-BeefTV-Video-Name"))
	if r.Header.Get("Content-Type") != "video/mp4" || nameErr != nil || name == "" || err != nil || size <= 0 || (r.ContentLength >= 0 && r.ContentLength != size) {
		http.Error(w, "成片保存请求无效", http.StatusBadRequest)
		return
	}
	// Wails' in-process HTTP request has no renderer-disconnect context.
	ctx, cancel := context.WithCancel(r.Context())
	defer cancel()
	if _, exists := h.app.videoExports.LoadOrStore(id, cancel); exists {
		http.Error(w, "成片正在保存", http.StatusConflict)
		return
	}
	defer h.app.videoExports.Delete(id)
	saved, err := h.app.saveToChosenPath(name, func(dest string) error {
		return bootstrap.WriteVideoExport(ctx, dest, r.Body, size)
	})
	if err != nil {
		http.Error(w, "成片保存未完成", http.StatusInternalServerError)
		return
	}
	w.Header().Set("Content-Type", "application/json")
	w.Header().Set("Cache-Control", "no-store")
	_ = json.NewEncoder(w).Encode(map[string]bool{"saved": saved})
}

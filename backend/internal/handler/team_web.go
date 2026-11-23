package handler

import (
	"compress/gzip"
	"errors"
	"io"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"strings"
)

func staticContentType(ext string) string {
	switch ext {
	case ".js", ".mjs":
		return "application/javascript; charset=utf-8"
	case ".css":
		return "text/css; charset=utf-8"
	case ".svg":
		return "image/svg+xml"
	case ".json":
		return "application/json; charset=utf-8"
	case ".wasm":
		return "application/wasm"
	default:
		return mime.TypeByExtension(ext)
	}
}

func compressibleStaticExt(ext string) bool {
	switch ext {
	case ".js", ".mjs", ".css", ".svg", ".json", ".wasm":
		return true
	default:
		return false
	}
}

func NewTeamWebHandler(api http.Handler, webDir string) (http.Handler, error) {
	if strings.TrimSpace(webDir) == "" {
		return api, nil
	}
	root, err := filepath.Abs(webDir)
	if err != nil {
		return nil, err
	}
	index := filepath.Join(root, "team.html")
	if info, err := os.Stat(index); err != nil || !info.Mode().IsRegular() {
		return nil, errors.New("成员界面目录缺少已构建的 team.html")
	}
	staticRoot, err := filepath.EvalSymlinks(filepath.Join(root, "static"))
	if err != nil {
		return nil, errors.New("成员界面目录缺少已构建的静态文件")
	}
	staticRoot, err = filepath.Abs(staticRoot)
	if err != nil {
		return nil, err
	}
	mux := http.NewServeMux()
	mux.Handle("/api/", api)
	mux.HandleFunc("/static/", func(w http.ResponseWriter, r *http.Request) {
		name := strings.TrimPrefix(r.URL.Path, "/static/")
		resolved, err := filepath.EvalSymlinks(filepath.Join(staticRoot, filepath.FromSlash(name)))
		if err != nil {
			http.NotFound(w, r)
			return
		}
		relative, err := filepath.Rel(staticRoot, resolved)
		if err != nil || relative == ".." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
			http.NotFound(w, r)
			return
		}
		info, err := os.Stat(resolved)
		if err != nil || !info.Mode().IsRegular() {
			http.NotFound(w, r)
			return
		}
		w.Header().Set("Cache-Control", "public, max-age=31536000, immutable")
		w.Header().Set("Vary", "Accept-Encoding")
		ext := strings.ToLower(filepath.Ext(resolved))
		if r.Method == http.MethodGet && r.Header.Get("Range") == "" && info.Size() >= 1024 && compressibleStaticExt(ext) && strings.Contains(strings.ToLower(r.Header.Get("Accept-Encoding")), "gzip") {
			file, openErr := os.Open(resolved)
			if openErr == nil {
				defer file.Close()
				if contentType := staticContentType(ext); contentType != "" {
					w.Header().Set("Content-Type", contentType)
				}
				w.Header().Set("Content-Encoding", "gzip")
				gz := gzip.NewWriter(w)
				_, _ = io.Copy(gz, file)
				_ = gz.Close()
				return
			}
		}
		http.ServeFile(w, r, resolved)
	})
	serveTeamPage := func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Cache-Control", "no-store")
		http.ServeFile(w, r, index)
	}
	mux.HandleFunc("/team", serveTeamPage)
	mux.HandleFunc("/team.html", serveTeamPage)
	mux.HandleFunc("/beef-logo.png", func(w http.ResponseWriter, r *http.Request) {
		http.ServeFile(w, r, filepath.Join(root, "beef-logo.png"))
	})
	mux.HandleFunc("/", func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/" {
			http.NotFound(w, r)
			return
		}
		http.Redirect(w, r, "/team", http.StatusTemporaryRedirect)
	})
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Referrer-Policy", "no-referrer")
		frameAncestors := "'none'"
		if r.URL.Path == "/team.html" && r.URL.Query().Get("editor") == "1" {
			frameAncestors = "'self'"
		}
		w.Header().Set("Content-Security-Policy", "default-src 'self'; connect-src 'self'; img-src 'self' data: blob:; media-src 'self' data: blob:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'; worker-src 'self' blob:; object-src 'none'; base-uri 'self'; frame-ancestors "+frameAncestors)
		mux.ServeHTTP(w, r)
	}), nil
}

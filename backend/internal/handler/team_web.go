package handler

import (
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strings"
)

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

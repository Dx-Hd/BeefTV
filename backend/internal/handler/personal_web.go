package handler

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"html"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

type PersonalWorkspaces interface {
	HandlerFor(model.TeamUser) (http.Handler, error)
}

func NewPersonalAccountWebHandler(teamWeb, ownerAPI, systemConfigAPI http.Handler, accounts *team.Service, workspaces PersonalWorkspaces, webDir string) (http.Handler, error) {
	root, err := filepath.Abs(webDir)
	if err != nil {
		return nil, err
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return nil, err
	}
	index, err := os.ReadFile(filepath.Join(root, "index.html"))
	if err != nil {
		return nil, fmt.Errorf("个人工作台目录缺少已构建的 index.html: %w", err)
	}
	if !bytes.Contains(index, []byte("<head>")) {
		return nil, fmt.Errorf("个人工作台页面格式无效")
	}
	policy := "default-src 'self'; connect-src 'self' http: https:; img-src 'self' data: blob: http: https:; media-src 'self' data: blob: http: https:; style-src 'self' 'unsafe-inline'; script-src 'self' 'wasm-unsafe-eval'"
	if start := bytes.Index(index, []byte("<script>")); start >= 0 {
		start += len("<script>")
		if end := bytes.Index(index[start:], []byte("</script>")); end >= 0 {
			digest := sha256.Sum256(index[start : start+end])
			policy += " 'sha256-" + base64.StdEncoding.EncodeToString(digest[:]) + "'"
		}
	}
	policy += "; worker-src 'self' blob:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'"
	if !bytes.Contains(index, []byte("<base ")) {
		index = bytes.Replace(index, []byte("<head>"), []byte("<head><base href=\"/\">"), 1)
	}

	authenticate := func(r *http.Request) (model.TeamUser, error) {
		cookie, err := r.Cookie(accountSessionCookie)
		if err != nil {
			return model.TeamUser{}, team.ErrCredentials
		}
		return accounts.AuthenticateAccount(cookie.Value)
	}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path := r.URL.Path
		if path == "/team" || path == "/team.html" || strings.HasPrefix(path, "/api/team/") || strings.HasPrefix(path, "/static/") || path == "/beef-logo.png" {
			teamWeb.ServeHTTP(w, r)
			return
		}
		if strings.HasPrefix(path, "/api/") {
			if !accountOriginAllowed(r) {
				personalFailure(w, http.StatusForbidden, "请求来源无效")
				return
			}
			user, err := authenticate(r)
			if err != nil {
				personalFailure(w, http.StatusUnauthorized, "账号登录已失效，请重新登录")
				return
			}
			binding := r.Header.Get("X-DXTV-Personal-Account")
			if binding == "" && (r.Method == http.MethodGet || r.Method == http.MethodHead) && personalResourceFile(path) {
				binding = r.URL.Query().Get("account")
			}
			if binding != user.ID {
				personalFailure(w, http.StatusConflict, "账号已切换，请刷新页面")
				return
			}
			w.Header().Set("Cache-Control", "private, no-store")
			if strings.HasPrefix(path, systemConfigAPIPrefix) {
				serveHostedSystemConfig(w, r, systemConfigAPI, user)
				return
			}
			if forbiddenPersonalAPI(r) {
				personalFailure(w, http.StatusForbidden, "当前账号无权访问该接口")
				return
			}
			if path == "/api/points/estimate" && r.Method == http.MethodPost {
				request := r.Clone(r.Context())
				request.Header = r.Header.Clone()
				request.Header.Del("Origin")
				request.Header.Del("Cookie")
				request.Header.Del("Authorization")
				request.Header.Del("X-Beeftv-Client")
				ownerAPI.ServeHTTP(w, request)
				return
			}
			handler, err := workspaces.HandlerFor(user)
			if err != nil {
				personalFailure(w, http.StatusServiceUnavailable, "个人工作区暂时无法加载，请稍后重试")
				return
			}
			handler.ServeHTTP(w, withPersonalAccount(r, user))
			return
		}
		if r.Method != http.MethodGet && r.Method != http.MethodHead {
			http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
			return
		}
		if file, ok := personalStaticFile(root, path); ok {
			http.ServeFile(w, r, file)
			return
		}
		if path != "/index.html" && filepath.Ext(path) != "" {
			http.NotFound(w, r)
			return
		}
		user, err := authenticate(r)
		if err != nil {
			http.Redirect(w, r, "/team", http.StatusSeeOther)
			return
		}
		if requested := r.URL.Query().Get("account"); requested != "" && requested != user.ID {
			http.Error(w, "账号已切换，请返回账号页面重新进入", http.StatusConflict)
			return
		}
		if path == "/settings" && r.URL.Query().Get("section") == "points" && team.AccountHasSystemPermission(user, "points") {
			w.Header().Set("Cache-Control", "no-store")
			http.Redirect(w, r, "/system-settings?section=points", http.StatusSeeOther)
			return
		}
		accountMeta := `<meta name="dxtv-personal-account" content="` + html.EscapeString(user.ID) + `">`
		contentPolicy := policy
		if path == "/system-settings" {
			sections := hostedSystemConfigSections(user)
			if len(sections) == 0 {
				w.Header().Set("Cache-Control", "no-store")
				http.Error(w, "当前账号无权管理系统配置", http.StatusForbidden)
				return
			}
			accountMeta += `<meta name="dxtv-system-config" content="` + strings.Join(sections, " ") + `">`
			contentPolicy += "; font-src 'self' data:"
		} else {
			if _, err := workspaces.HandlerFor(user); err != nil {
				http.Error(w, "个人工作区暂时无法加载，请稍后重试", http.StatusServiceUnavailable)
				return
			}
			accountMeta += `<meta name="dxtv-personal-workspace" content="true">`
		}
		w.Header().Set("Cache-Control", "no-store")
		w.Header().Set("Content-Type", "text/html; charset=utf-8")
		w.Header().Set("Content-Security-Policy", contentPolicy)
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Referrer-Policy", "no-referrer")
		_, _ = w.Write(bytes.Replace(index, []byte("<head>"), []byte("<head>"+accountMeta), 1))
	}), nil
}

func personalResourceFile(path string) bool {
	parts := strings.Split(strings.TrimPrefix(path, "/"), "/")
	return len(parts) == 4 && parts[0] == "api" && parts[1] == "resources" && parts[2] != "" && parts[3] == "file"
}

func personalStaticFile(root, path string) (string, bool) {
	name := strings.TrimPrefix(path, "/")
	parts := strings.Split(name, "/")
	switch parts[0] {
	case "beef-mark.png", "beeftv-donation-qr.png", "beeftv-wechat-qr.png", "logo.svg":
		if len(parts) != 1 {
			return "", false
		}
	case "canvas", "icons", "images", "licenses", "lighting-presets", "mediapipe", "short-drama-styles", "three":
	default:
		return "", false
	}
	resolved, err := filepath.EvalSymlinks(filepath.Join(root, filepath.FromSlash(name)))
	if err != nil {
		return "", false
	}
	relative, err := filepath.Rel(root, resolved)
	if err != nil || relative == ".." || strings.HasPrefix(relative, ".."+string(filepath.Separator)) {
		return "", false
	}
	info, err := os.Stat(resolved)
	if err != nil || !info.Mode().IsRegular() {
		return "", false
	}
	return resolved, true
}

func forbiddenPersonalAPI(r *http.Request) bool {
	path := r.URL.Path
	if path == "/api/ops/canvas.document.commit" && r.Method == http.MethodPost {
		return false
	}
	if hostedSystemConfigPermission(r.Method, path) == "points" {
		return true
	}
	for _, prefix := range []string{"/api/teams", "/api/team-entry", "/api/settings/reference-storage", "/api/ops", "/api/agent", "/api/agent-clients", "/api/assistant", "/api/diagnostics", "/api/media-upscale", "/api/beeftv/connection/topup", "/api/skills/market"} {
		if path == prefix || strings.HasPrefix(path, prefix+"/") {
			return true
		}
	}
	if strings.HasPrefix(path, "/api/beeftv/connection") {
		return r.Method != http.MethodGet || path != "/api/beeftv/connection" || r.URL.RawQuery != ""
	}
	if path == "/api/plugins" || strings.HasPrefix(path, "/api/plugins/") {
		return r.Method != http.MethodGet || (path != "/api/plugins/catalog" && path != "/api/plugins/status" && path != "/api/plugins/packages/enabled")
	}
	if path == "/api/skills" || strings.HasPrefix(path, "/api/skills/") {
		return r.Method != http.MethodGet && r.Method != http.MethodHead
	}
	return false
}

func personalFailure(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.Header().Set("Cache-Control", "no-store")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"code": status, "msg": message})
}

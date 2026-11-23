package handler

import (
	"context"
	"errors"
	"net"
	"net/http"
	"net/url"
	"os"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

const accountSessionCookie = "dxtv_account_session"

type personalAccountKey struct{}

func withPersonalAccount(r *http.Request, user model.TeamUser) *http.Request {
	return r.WithContext(context.WithValue(r.Context(), personalAccountKey{}, user))
}

func personalAccount(r *http.Request) (model.TeamUser, bool) {
	user, ok := r.Context().Value(personalAccountKey{}).(model.TeamUser)
	return user, ok
}

func isLoopbackRemote(remoteAddr string) bool {
	host := strings.TrimSpace(remoteAddr)
	if parsedHost, _, err := net.SplitHostPort(host); err == nil {
		host = parsedHost
	}
	ip := net.ParseIP(strings.Trim(host, "[]"))
	return ip != nil && ip.IsLoopback()
}

func requestIsHTTPS(r *http.Request) bool {
	if r.TLS != nil {
		return true
	}
	return isLoopbackRemote(r.RemoteAddr) && strings.EqualFold(strings.TrimSpace(r.Header.Get("X-Forwarded-Proto")), "https")
}

func setAccountSessionCookie(w http.ResponseWriter, r *http.Request, value string, maxAge int) {
	http.SetCookie(w, &http.Cookie{
		Name:     accountSessionCookie,
		Value:    value,
		Path:     "/",
		MaxAge:   maxAge,
		HttpOnly: true,
		Secure:   requestIsHTTPS(r),
		SameSite: http.SameSiteStrictMode,
	})
}

func accountSessionToken(r *http.Request) (string, bool) {
	authorization := strings.TrimSpace(r.Header.Get("Authorization"))
	if authorization != "" {
		if !strings.HasPrefix(authorization, "Bearer ") {
			return "", false
		}
		return strings.TrimPrefix(authorization, "Bearer "), false
	}
	cookie, err := r.Cookie(accountSessionCookie)
	if err != nil {
		return "", false
	}
	return cookie.Value, true
}

func accountOriginAllowed(r *http.Request) bool {
	origin := strings.TrimSpace(r.Header.Get("Origin"))
	if origin == "" {
		return r.Method == http.MethodGet || r.Method == http.MethodHead || r.Method == http.MethodOptions
	}
	parsed, err := url.Parse(origin)
	if err != nil || parsed.User != nil || parsed.Path != "" || parsed.RawQuery != "" || parsed.Fragment != "" {
		return false
	}
	scheme := "http"
	if requestIsHTTPS(r) {
		scheme = "https"
	}
	return strings.EqualFold(parsed.Scheme, scheme) && strings.EqualFold(parsed.Host, r.Host)
}

func requiredSystemConfigPermission(method, path string) string {
	switch {
	case (method == http.MethodPut && path == "/api/workspace/model-config") || (method == http.MethodPost && path == "/api/workspace/model-config/capability"):
		return "channels"
	case path == "/api/settings/reference-storage" || strings.HasPrefix(path, "/api/settings/reference-storage/") || (method == http.MethodPatch && path == "/api/workspace/canvas-document-limit"):
		return "storage"
	case path == "/api/settings/point-rates" || strings.HasPrefix(path, "/api/settings/point-rates/") ||
		path == "/api/settings/image-point-rates" || strings.HasPrefix(path, "/api/settings/image-point-rates/") ||
		path == "/api/settings/audio-point-rates" || strings.HasPrefix(path, "/api/settings/audio-point-rates/") ||
		path == "/api/settings/text-point-rates" || strings.HasPrefix(path, "/api/settings/text-point-rates/") ||
		path == "/api/settings/catalog-price-reference" || strings.HasPrefix(path, "/api/settings/catalog-price-reference/"):
		return "points"
	case path == "/api/agent-clients" || strings.HasPrefix(path, "/api/agent-clients/"):
		return "agents"
	default:
		return ""
	}
}

func EnforceSystemConfigPermissionMiddleware(accounts *team.Service) gin.HandlerFunc {
	return func(c *gin.Context) {
		if accounts == nil {
			c.Next()
			return
		}
		permission := requiredSystemConfigPermission(c.Request.Method, c.Request.URL.Path)
		if permission == "" {
			c.Next()
			return
		}
		requireForAll := strings.EqualFold(strings.TrimSpace(os.Getenv("CANVAS_REQUIRE_ACCOUNT_FOR_ADMIN")), "true")
		_, cookieErr := c.Request.Cookie(accountSessionCookie)
		hasCookie := cookieErr == nil
		hasHeader := strings.TrimSpace(c.GetHeader("X-DXTV-Account")) != ""
		if !requireForAll && !hasCookie && !hasHeader {
			c.Next()
			return
		}
		token, _ := accountSessionToken(c.Request)
		if _, allowed := accounts.CheckAccountSystemPermission(token, permission); !allowed {
			fail(c, http.StatusForbidden, errors.New("当前账号无权访问或修改此项系统配置"))
			c.Abort()
			return
		}
		c.Next()
	}
}

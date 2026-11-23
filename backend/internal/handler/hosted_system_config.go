package handler

import (
	"context"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

const systemConfigAPIPrefix = "/api/system-config/"

type hostedSystemConfigKey struct{}

type hostedSystemConfigPrincipal struct {
	accountID     string
	permission    string
	pricingModels bool
}

func hostedSystemConfig(r *http.Request) (hostedSystemConfigPrincipal, bool) {
	principal, ok := r.Context().Value(hostedSystemConfigKey{}).(hostedSystemConfigPrincipal)
	return principal, ok
}

func hostedSystemConfigPermission(method, path string) string {
	switch path {
	case "/api/workspace/model-config":
		if method == http.MethodGet || method == http.MethodPut {
			return "channels"
		}
	case "/api/workspace/model-config/capability", "/api/ai/models", "/api/ai/request-urls":
		if method == http.MethodPost {
			return "channels"
		}
	case "/api/plugins/catalog":
		if method == http.MethodGet {
			return "channels"
		}
	case "/api/settings/point-rates", "/api/settings/image-point-rates", "/api/settings/audio-point-rates",
		"/api/settings/text-point-rates", "/api/settings/art-critique-point-rates",
		"/api/settings/upscale-point-rates", "/api/settings/transcription-point-rates":
		if method == http.MethodGet || method == http.MethodPut {
			return "points"
		}
	case "/api/settings/catalog-price-reference", "/api/settings/transcription-models/refresh":
		if method == http.MethodPost {
			return "points"
		}
	case "/api/media-upscale/capabilities":
		if method == http.MethodGet {
			return "points"
		}
	}
	return ""
}

func serveHostedSystemConfig(w http.ResponseWriter, r *http.Request, api http.Handler, user model.TeamUser) {
	path := "/api/" + strings.TrimPrefix(r.URL.Path, systemConfigAPIPrefix)
	permission := hostedSystemConfigPermission(r.Method, path)
	if permission == "" {
		personalFailure(w, http.StatusNotFound, "请求不存在")
		return
	}
	principal := hostedSystemConfigPrincipal{accountID: user.ID, permission: permission}
	if !team.AccountHasSystemPermission(user, permission) {
		if r.Method != http.MethodGet || path != "/api/workspace/model-config" || !team.AccountHasSystemPermission(user, "points") {
			personalFailure(w, http.StatusForbidden, "当前账号无权访问或修改此项系统配置")
			return
		}
		principal.permission = "points"
		principal.pricingModels = true
	}

	request := r.Clone(context.WithValue(r.Context(), hostedSystemConfigKey{}, principal))
	request.URL.Path = path
	request.URL.RawPath = ""
	// Authenticated account scope is supplied by this gateway, independent of caller-supplied client credentials.
	for _, header := range []string{"Cookie", "Authorization", "X-Beeftv-Client", "X-Beeftv-Owner", "X-Beeftv-Agent-Turn", "X-Beeftv-Agent-Token"} {
		request.Header.Del(header)
	}
	api.ServeHTTP(w, request)
}

func hostedSystemConfigSections(user model.TeamUser) []string {
	var sections []string
	for _, permission := range []string{"channels", "points"} {
		if team.AccountHasSystemPermission(user, permission) {
			sections = append(sections, permission)
		}
	}
	return sections
}

func pricingModelConfig(config map[string]any) map[string]any {
	channels, _ := config["channels"].([]any)
	projected := make([]map[string]any, 0, len(channels))
	for _, item := range channels {
		channel, ok := item.(map[string]any)
		if !ok {
			continue
		}
		entry := make(map[string]any)
		for _, field := range []string{"id", "name", "models", "modelProfiles", "enabled", "scope", "pinned", "apiFormat", "interfaceType"} {
			if value, exists := channel[field]; exists {
				entry[field] = value
			}
		}
		projected = append(projected, entry)
	}
	return map[string]any{"channels": projected}
}

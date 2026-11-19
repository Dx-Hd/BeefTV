package handler

import (
	"context"
	"net/http"
	"net/url"
	"strings"

	"infinite-canvas/backend/internal/model"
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

func setAccountSessionCookie(w http.ResponseWriter, r *http.Request, value string, maxAge int) {
	http.SetCookie(w, &http.Cookie{
		Name:     accountSessionCookie,
		Value:    value,
		Path:     "/",
		MaxAge:   maxAge,
		HttpOnly: true,
		Secure:   r.TLS != nil,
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
	if r.TLS != nil {
		scheme = "https"
	}
	return strings.EqualFold(parsed.Scheme, scheme) && strings.EqualFold(parsed.Host, r.Host)
}

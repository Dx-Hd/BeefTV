package bootstrap

import (
	"context"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestHostedSystemConfigFollowsAccountAcrossSessions(t *testing.T) {
	t.Setenv("CANVAS_REQUIRE_ACCOUNT_FOR_ADMIN", "true")
	t.Setenv("CANVAS_REGISTRATION_ENABLED", "false")
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	webDir := t.TempDir()
	if err := os.Mkdir(filepath.Join(webDir, "static"), 0700); err != nil {
		t.Fatal(err)
	}
	for name, contents := range map[string]string{"team.html": "team", "index.html": "<html><head></head><body>workspace</body></html>"} {
		if err := os.WriteFile(filepath.Join(webDir, name), []byte(contents), 0600); err != nil {
			t.Fatal(err)
		}
	}
	rt, err := Open(context.Background(), Config{
		Profile: ProfileServer, DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0",
		TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })

	type account struct {
		id     string
		cookie *http.Cookie
	}
	const origin = "https://beeftv.example"
	call := func(actor account, method, path, body, requestOrigin string, want int) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest(method, origin+path, strings.NewReader(body))
		if actor.cookie != nil {
			req.AddCookie(actor.cookie)
			req.Header.Set("X-DXTV-Account", actor.id)
			req.Header.Set("X-DXTV-Personal-Account", actor.id)
		}
		req.Header.Set("Origin", requestOrigin)
		req.Header.Set("Content-Type", "application/json")
		rec := httptest.NewRecorder()
		rt.teamHandler.ServeHTTP(rec, req)
		if rec.Code != want {
			t.Fatalf("%s %s = %d, want %d: %s", method, path, rec.Code, want, rec.Body)
		}
		return rec
	}
	login := func(path, credentials string) account {
		t.Helper()
		result := call(account{}, http.MethodPost, path, credentials, origin, http.StatusOK)
		var payload struct {
			Data struct {
				User struct{ ID string }
			}
		}
		if err := json.Unmarshal(result.Body.Bytes(), &payload); err != nil || payload.Data.User.ID == "" {
			t.Fatalf("missing account ID: %v", err)
		}
		cookies := result.Result().Cookies()
		if len(cookies) != 1 || !cookies[0].HttpOnly || !cookies[0].Secure {
			t.Fatal("missing protected session cookie")
		}
		return account{id: payload.Data.User.ID, cookie: cookies[0]}
	}
	const models = "/api/system-config/workspace/model-config"
	const rates = "/api/system-config/settings/text-point-rates"
	call(account{}, http.MethodGet, models, "", "", http.StatusUnauthorized)
	call(account{}, http.MethodGet, "/system-settings", "", "", http.StatusSeeOther)
	const ownerCredentials = `{"login":"fixture-owner","displayName":"Owner","password":"synthetic-password"}`
	owner := login("/api/team/register", ownerCredentials)
	second := login("/api/team/account/login", ownerCredentials)
	if owner.id != second.id || owner.cookie.Value == second.cookie.Value {
		t.Fatal("expected two independent sessions for the same account")
	}
	page := call(second, http.MethodGet, "/system-settings", "", "", http.StatusOK)
	if !strings.Contains(page.Body.String(), `name="dxtv-system-config" content="channels points"`) || page.Header().Get("Cache-Control") != "no-store" {
		t.Fatal("administrator did not receive the authenticated settings page")
	}
	call(owner, http.MethodGet, "/api/system-config/workspace/bootstrap", "", "", http.StatusNotFound)
	call(owner, http.MethodPut, models, `{}`, "https://other.example", http.StatusForbidden)

	provider := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path != "/v1/models" || r.Header.Get("Authorization") != "Bearer fixture-model-key" || r.Header.Get("X-Tenant") != "fixture-header" {
			http.Error(w, "fixture credential mismatch", http.StatusUnauthorized)
			return
		}
		w.Header().Set("Content-Type", "application/json")
		_, _ = w.Write([]byte(`{"data":[{"id":"fixture-text"}]}`))
	}))
	t.Cleanup(provider.Close)
	modelConfig := `{"config":{"channels":[{"id":"fixture","name":"Shared models","baseUrl":"` + provider.URL + `/v1","apiFormat":"openai","apiKey":"fixture-model-key","headers":[{"name":"X-Tenant","value":"fixture-header"}],"models":["fixture-text"]}]},"expectedRevision":0}`
	call(owner, http.MethodPut, models, modelConfig, origin, http.StatusOK)
	read := call(second, http.MethodGet, models, "", "", http.StatusOK).Body.String()
	if !strings.Contains(read, `"hasApiKey":true`) || strings.Contains(read, "fixture-model-key") || strings.Contains(read, "fixture-header") {
		t.Fatal("global model read did not redact credentials")
	}
	call(second, http.MethodPut, models, modelConfig, origin, http.StatusConflict)
	edit := strings.NewReplacer("Shared models", "Updated models", `"fixture-model-key"`, `""`, `[{"name":"X-Tenant","value":"fixture-header"}]`, "[]", `"expectedRevision":0`, `"expectedRevision":1`).Replace(modelConfig)
	call(second, http.MethodPut, models, edit, origin, http.StatusOK)
	stored, err := rt.service.ReadLocalModelConfig()
	if err != nil || !strings.Contains(string(stored), "fixture-model-key") || !strings.Contains(string(stored), "fixture-header") {
		t.Fatalf("editing the same endpoint did not preserve its credentials: %v", err)
	}
	catalogRequest := `{"baseUrl":"` + provider.URL + `/v1","apiFormat":"openai","channelId":"fixture"}`
	catalogRoute := "/api/system-config/ai/models"
	if result := call(second, http.MethodPost, catalogRoute, catalogRequest, origin, http.StatusOK).Body.String(); !strings.Contains(result, "fixture-text") || strings.Contains(result, "fixture-model-key") {
		t.Fatal("catalog did not use the stored configuration securely")
	}
	move := strings.NewReplacer(provider.URL, "https://alternative.example", `"expectedRevision":1`, `"expectedRevision":2`).Replace(edit)
	call(second, http.MethodPut, models, move, origin, http.StatusOK)
	stored, err = rt.service.ReadLocalModelConfig()
	if err != nil || strings.Contains(string(stored), "fixture-model-key") || strings.Contains(string(stored), "fixture-header") {
		t.Fatalf("credentials were carried to a changed endpoint: %v", err)
	}

	const textRate = `{"revision":0,"items":[{"modelKey":"fixture::fixture-text","pointsPerCall":12,"maxOutputTokens":2048}]}`
	call(owner, http.MethodPut, rates, textRate, origin, http.StatusOK)
	if !strings.Contains(call(second, http.MethodGet, rates, "", "", http.StatusOK).Body.String(), `"pointsPerCall":12`) {
		t.Fatal("second session did not read the shared pricing")
	}
	for _, rate := range []string{"point", "image-point", "audio-point", "upscale-point", "art-critique-point", "transcription-point"} {
		call(second, http.MethodGet, "/api/system-config/settings/"+rate+"-rates", "", "", http.StatusOK)
	}
	call(second, http.MethodGet, "/api/system-config/media-upscale/capabilities", "", "", http.StatusOK)

	const memberCredentials = `{"login":"fixture-member","displayName":"Member","password":"synthetic-password"}`
	call(owner, http.MethodPost, "/api/team/account/system-permissions/users", memberCredentials, origin, http.StatusOK)
	member := login("/api/team/account/login", memberCredentials)
	call(member, http.MethodPost, "/api/team/account/teams", `{"name":"Fixture team"}`, origin, http.StatusOK)
	call(member, http.MethodGet, "/system-settings", "", "", http.StatusForbidden)
	call(member, http.MethodGet, models, "", "", http.StatusForbidden)
	call(member, http.MethodPut, models, modelConfig, origin, http.StatusForbidden)
	call(member, http.MethodPut, rates, textRate, origin, http.StatusForbidden)
	call(member, http.MethodGet, "/api/settings/upscale-point-rates", "", "", http.StatusForbidden)

	const personalConfig = `{"config":{"channels":[{"id":"personal","name":"Personal models","baseUrl":"https://personal.example/v1","apiFormat":"openai","models":["personal-text"]}]},"expectedRevision":0}`
	call(member, http.MethodPut, "/api/workspace/model-config", personalConfig, origin, http.StatusOK)
	if strings.Contains(call(second, http.MethodGet, models, "", "", http.StatusOK).Body.String(), "personal-text") {
		t.Fatal("personal model write reached the global configuration")
	}
	grantPath := "/api/team/account/system-permissions/" + member.id
	call(owner, http.MethodPut, grantPath, `{"permissions":["channels"]}`, origin, http.StatusOK)
	call(member, http.MethodGet, models, "", "", http.StatusOK)
	call(member, http.MethodGet, rates, "", "", http.StatusForbidden)
	call(owner, http.MethodPut, grantPath, `{"permissions":["points"]}`, origin, http.StatusOK)
	catalog := call(member, http.MethodGet, models, "", "", http.StatusOK).Body.String()
	if !strings.Contains(catalog, "fixture-text") || strings.Contains(catalog, "alternative.example") {
		t.Fatal("pricing grant did not receive a model-only catalog")
	}
	call(member, http.MethodPut, models, modelConfig, origin, http.StatusForbidden)
	call(member, http.MethodPost, catalogRoute, catalogRequest, origin, http.StatusForbidden)
	call(member, http.MethodGet, rates, "", "", http.StatusOK)
	call(owner, http.MethodPut, grantPath, `{"permissions":[]}`, origin, http.StatusOK)
	call(member, http.MethodGet, rates, "", "", http.StatusForbidden)
	call(second, http.MethodPost, "/api/team/account/logout", "", origin, http.StatusOK)
	call(second, http.MethodGet, rates, "", "", http.StatusUnauthorized)
	call(owner, http.MethodGet, rates, "", "", http.StatusOK)
}

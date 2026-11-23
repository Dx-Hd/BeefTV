package bootstrap

import (
	"bytes"
	"context"
	"encoding/json"
	"net/http"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// 主界面账号入口要求主监听同源提供团队 API；会话 Cookie 不区分端口，
// 主端口注册的账号必须也能在独立团队监听上继续使用。
func TestTeamAPIAvailableOnMainListener(t *testing.T) {
	webDir, dataDir := t.TempDir(), t.TempDir()
	if err := os.Mkdir(filepath.Join(webDir, "static"), 0700); err != nil {
		t.Fatal(err)
	}
	for name, contents := range map[string]string{"team.html": "team", "index.html": "<html><head></head><body>personal</body></html>"} {
		if err := os.WriteFile(filepath.Join(webDir, name), []byte(contents), 0600); err != nil {
			t.Fatal(err)
		}
	}
	config := Config{DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second}
	rt, err := Open(context.Background(), config)
	if err != nil {
		t.Fatal(err)
	}
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	client := &http.Client{Timeout: 30 * time.Second}
	t.Cleanup(client.CloseIdleConnections)
	mainBase := "http://" + rt.listener.Addr().String()
	teamBase := "http://" + rt.teamListener.Addr().String()

	call := func(method, url string, body []byte, cookie *http.Cookie, origin string) (*http.Response, map[string]any) {
		t.Helper()
		req, err := http.NewRequest(method, url, bytes.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		if body != nil {
			req.Header.Set("Content-Type", "application/json")
		}
		if cookie != nil {
			req.AddCookie(cookie)
		}
		if origin != "" {
			req.Header.Set("Origin", origin)
		}
		res, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		defer res.Body.Close()
		var envelope map[string]any
		if err := json.NewDecoder(res.Body).Decode(&envelope); err != nil {
			t.Fatalf("%s %s: decode: %v", method, url, err)
		}
		return res, envelope
	}
	sessionCookie := func(res *http.Response) *http.Cookie {
		t.Helper()
		for _, cookie := range res.Cookies() {
			if cookie.Name == "dxtv_account_session" && cookie.Value != "" {
				return cookie
			}
		}
		t.Fatal("expected account session cookie")
		return nil
	}

	registration := []byte(`{"login":"qoder-main-mount","displayName":"主界面挂载","password":"isolated-test-password"}`)
	res, data := call(http.MethodPost, mainBase+"/api/team/register", registration, nil, mainBase)
	if res.StatusCode != http.StatusOK || data["code"] != float64(0) {
		t.Fatalf("main listener register failed: status=%d body=%v", res.StatusCode, data)
	}
	cookie := sessionCookie(res)

	res, data = call(http.MethodGet, mainBase+"/api/team/account/me", nil, cookie, "")
	if res.StatusCode != http.StatusOK || data["code"] != float64(0) {
		t.Fatalf("main listener account me failed: status=%d body=%v", res.StatusCode, data)
	}
	if user, _ := data["data"].(map[string]any); user == nil || user["user"].(map[string]any)["login"] != "qoder-main-mount" {
		t.Fatalf("main listener returned wrong account: %v", data["data"])
	}

	res, data = call(http.MethodGet, teamBase+"/api/team/account/me", nil, cookie, "")
	if res.StatusCode != http.StatusOK || data["code"] != float64(0) {
		t.Fatalf("team listener must accept the same session cookie: status=%d body=%v", res.StatusCode, data)
	}

	res, data = call(http.MethodPost, mainBase+"/api/team/account/login", []byte(`{"login":"qoder-main-mount","password":"isolated-test-password"}`), nil, mainBase)
	if res.StatusCode != http.StatusOK || data["code"] != float64(0) {
		t.Fatalf("main listener login failed: status=%d body=%v", res.StatusCode, data)
	}

	res, _ = call(http.MethodGet, mainBase+"/api/team/account/me", nil, nil, "")
	if res.StatusCode != http.StatusUnauthorized {
		t.Fatalf("anonymous account me must stay unauthorized, got %d", res.StatusCode)
	}

	res, _ = call(http.MethodPost, mainBase+"/api/team/account/login", []byte(`{"login":"qoder-main-mount","password":"isolated-test-password"}`), nil, "http://evil.example")
	if res.StatusCode != http.StatusForbidden {
		t.Fatalf("foreign origin login must stay forbidden, got %d", res.StatusCode)
	}
}
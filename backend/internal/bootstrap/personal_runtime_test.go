package bootstrap

import (
	"bytes"
	"context"
	"encoding/json"
	"image"
	"image/png"
	"io"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/points"
)

func TestPersonalAccountWorkspacesRemainIsolated(t *testing.T) {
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
	open := func() *Runtime {
		t.Helper()
		rt, err := Open(context.Background(), config)
		if err != nil {
			t.Fatal(err)
		}
		if err := rt.Start(); err != nil {
			t.Fatal(err)
		}
		return rt
	}
	rt := open()
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	client := &http.Client{Timeout: 30 * time.Second, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	t.Cleanup(client.CloseIdleConnections)
	base := func() string { return "http://" + rt.teamListener.Addr().String() }
	call := func(method, url string, body []byte, cookie *http.Cookie, binding, origin string) (*http.Response, []byte) {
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
		if binding != "" {
			req.Header.Set("X-DXTV-Personal-Account", binding)
		}
		if origin != "" {
			req.Header.Set("Origin", origin)
		}
		res, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(res.Body)
		_ = res.Body.Close()
		if err != nil {
			t.Fatal(err)
		}
		return res, data
	}
	check := func(res *http.Response, data []byte, want int) {
		t.Helper()
		if res.StatusCode != want {
			t.Fatalf("%s %s: got %d, want %d: %s", res.Request.Method, res.Request.URL.Path, res.StatusCode, want, data)
		}
	}
	type account struct {
		id     string
		cookie *http.Cookie
	}
	register := func(name string) account {
		t.Helper()
		body, _ := json.Marshal(map[string]string{"login": name, "displayName": name, "password": "synthetic-password"})
		res, data := call(http.MethodPost, base()+"/api/team/register", body, nil, "", base())
		check(res, data, http.StatusOK)
		var payload struct {
			Data struct {
				User struct {
					ID string `json:"id"`
				} `json:"user"`
			} `json:"data"`
		}
		if err := json.Unmarshal(data, &payload); err != nil || payload.Data.User.ID == "" {
			t.Fatalf("invalid registration response: %v", err)
		}
		cookies := res.Cookies()
		if len(cookies) != 1 || !cookies[0].HttpOnly || cookies[0].SameSite != http.SameSiteStrictMode || cookies[0].Path != "/" {
			t.Fatal("account session cookie is not protected")
		}
		return account{id: payload.Data.User.ID, cookie: cookies[0]}
	}
	res, data := call(http.MethodGet, base()+"/", nil, nil, "", "")
	check(res, data, http.StatusSeeOther)
	res, data = call(http.MethodGet, base()+"/api/workspace/bootstrap", nil, nil, "", "")
	check(res, data, http.StatusUnauthorized)
	registration := []byte(`{"login":"synthetic-cross-origin","displayName":"fixture","password":"synthetic-password"}`)
	res, data = call(http.MethodPost, base()+"/api/team/register", registration, nil, "", "http://invalid.example")
	check(res, data, http.StatusForbidden)
	alice, bob := register("synthetic-alice"), register("synthetic-bob")
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	_, err = points.New(rt.db).Save(0, []points.Rate{
		{ModelKey: "fixture::video", Resolution: "480p", PointsPerSecond: 13, APICostMicros: 250000},
		{ModelKey: "fixture::video", Resolution: "720p", PointsPerSecond: 27, APICostMicros: 550000},
	}, owner.ID)
	if err != nil {
		t.Fatal(err)
	}
	estimate := []byte(`{"targets":[{"modelKey":"fixture::video","kind":"video","parameters":{"size":"16:9","vquality":"480p","seconds":"15"}},{"modelKey":"fixture::video","kind":"video","parameters":{"size":"16:9","vquality":"720p","seconds":"15"}}]}`)
	res, data = call(http.MethodPost, base()+"/api/points/estimate", estimate, alice.cookie, alice.id, base())
	check(res, data, http.StatusOK)
	if !bytes.Contains(data, []byte(`"amount":195`)) || !bytes.Contains(data, []byte(`"amount":405`)) || bytes.Contains(data, []byte("apiCost")) {
		t.Fatalf("unexpected public point estimate: %s", data)
	}
	var forwarded atomic.Int32
	local := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		forwarded.Add(1)
		w.WriteHeader(http.StatusOK)
	}))
	defer local.Close()
	relay, err := http.NewRequest(http.MethodPost, base()+"/api/ai/custom", strings.NewReader(`{}`))
	if err != nil {
		t.Fatal(err)
	}
	relay.AddCookie(alice.cookie)
	relay.Header.Set("Origin", base())
	relay.Header.Set("Content-Type", "application/json")
	relay.Header.Set("Authorization", "Bearer fixture")
	relay.Header.Set("X-DXTV-Personal-Account", alice.id)
	relay.Header.Set("X-Canvas-Upstream-URL", local.URL+"/v1/chat/completions")
	relay.Header.Set("X-Canvas-Upstream-Format", "openai")
	relayResponse, err := client.Do(relay)
	if err != nil {
		t.Fatal(err)
	}
	_ = relayResponse.Body.Close()
	if relayResponse.StatusCode < 400 || forwarded.Load() != 0 {
		t.Fatal("personal relay reached a local service")
	}
	bootstrap := func(a account) string {
		t.Helper()
		page, pageBody := call(http.MethodGet, base()+"/", nil, a.cookie, "", "")
		check(page, pageBody, http.StatusOK)
		if !bytes.Contains(pageBody, []byte(`name="dxtv-personal-account" content="`+a.id+`"`)) {
			t.Fatal("personal page does not bind its account")
		}
		response, body := call(http.MethodGet, base()+"/api/workspace/bootstrap", nil, a.cookie, a.id, "")
		check(response, body, http.StatusOK)
		var payload struct {
			Data struct {
				Workspace struct {
					ID string `json:"id"`
				} `json:"workspace"`
				User struct {
					Username string `json:"username"`
					Role     string `json:"role"`
				} `json:"user"`
			} `json:"data"`
		}
		if err := json.Unmarshal(body, &payload); err != nil || payload.Data.Workspace.ID == "" || payload.Data.User.Role != "user" {
			t.Fatalf("invalid workspace bootstrap: %v %s", err, body)
		}
		return payload.Data.Workspace.ID
	}
	aliceWorkspace, bobWorkspace := bootstrap(alice), bootstrap(bob)
	if aliceWorkspace == bobWorkspace {
		t.Fatal("different accounts share a workspace id")
	}
	res, data = call(http.MethodGet, base()+"/?account="+alice.id, nil, bob.cookie, "", "")
	check(res, data, http.StatusConflict)
	for _, path := range []string{"/api/team/account/teams", "/api/team/account/logout"} {
		req, err := http.NewRequest(http.MethodPost, base()+path, strings.NewReader(`{"name":"fixture"}`))
		if err != nil {
			t.Fatal(err)
		}
		req.AddCookie(bob.cookie)
		req.Header.Set("Origin", base())
		req.Header.Set("Content-Type", "application/json")
		req.Header.Set("X-DXTV-Account", alice.id)
		response, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		_ = response.Body.Close()
		if response.StatusCode != http.StatusConflict || len(response.Cookies()) != 0 {
			t.Fatalf("stale team account request %s returned %d", path, response.StatusCode)
		}
	}
	res, data = call(http.MethodGet, base()+"/api/team/account/me", nil, bob.cookie, "", "")
	check(res, data, http.StatusOK)
	res, data = call(http.MethodGet, base()+"/api/workspace/bootstrap", nil, bob.cookie, alice.id, "")
	check(res, data, http.StatusConflict)
	res, data = call(http.MethodGet, base()+"/api/workspace/bootstrap?account="+bob.id, nil, bob.cookie, "", "")
	check(res, data, http.StatusConflict)
	res, data = call(http.MethodGet, base()+"/api/resources/missing/file?account="+alice.id, nil, bob.cookie, "", "")
	check(res, data, http.StatusConflict)
	res, data = call(http.MethodGet, base()+"/api/resources/missing/file?account="+bob.id, nil, bob.cookie, "", "")
	if res.StatusCode == http.StatusConflict || res.StatusCode == http.StatusUnauthorized {
		t.Fatalf("matching media binding rejected: %d", res.StatusCode)
	}
	var picture bytes.Buffer
	if err := png.Encode(&picture, image.NewRGBA(image.Rect(0, 0, 2, 2))); err != nil {
		t.Fatal(err)
	}
	var upload bytes.Buffer
	writer := multipart.NewWriter(&upload)
	part, err := writer.CreateFormFile("file", "fixture.png")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := part.Write(picture.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := writer.WriteField("kind", "image"); err != nil {
		t.Fatal(err)
	}
	if err := writer.Close(); err != nil {
		t.Fatal(err)
	}
	request, err := http.NewRequest(http.MethodPost, base()+"/api/resources", &upload)
	if err != nil {
		t.Fatal(err)
	}
	request.AddCookie(alice.cookie)
	request.Header.Set("Origin", base())
	request.Header.Set("X-DXTV-Personal-Account", alice.id)
	request.Header.Set("Content-Type", writer.FormDataContentType())
	res, err = client.Do(request)
	if err != nil {
		t.Fatal(err)
	}
	data, err = io.ReadAll(res.Body)
	_ = res.Body.Close()
	if err != nil {
		t.Fatal(err)
	}
	check(res, data, http.StatusOK)
	var uploaded struct {
		Data struct {
			Resource struct {
				ID string `json:"id"`
			} `json:"resource"`
		} `json:"data"`
	}
	if err := json.Unmarshal(data, &uploaded); err != nil || uploaded.Data.Resource.ID == "" {
		t.Fatalf("invalid uploaded resource: %v", err)
	}
	mediaPath := "/api/resources/" + uploaded.Data.Resource.ID + "/file?account="
	res, data = call(http.MethodGet, base()+mediaPath+alice.id, nil, alice.cookie, "", "")
	check(res, data, http.StatusOK)
	if !bytes.Equal(data, picture.Bytes()) || res.Header.Get("Cache-Control") != "private, no-store" {
		t.Fatal("personal image delivery was not private or did not match the upload")
	}
	res, data = call(http.MethodGet, base()+mediaPath+alice.id, nil, bob.cookie, "", "")
	check(res, data, http.StatusConflict)
	res, data = call(http.MethodGet, base()+mediaPath+bob.id, nil, bob.cookie, "", "")
	check(res, data, http.StatusNotFound)
	ownerCanvas := []byte(`{"project":{"id":"owner-canvas","title":"Owner preserved canvas","revision":0,"nodes":[],"connections":[]}}`)
	res, data = call(http.MethodPut, rt.BaseURL()+"/canvas-projects/owner-canvas", ownerCanvas, nil, "", "")
	check(res, data, http.StatusOK)
	canvas := []byte(`{"project":{"id":"alice-canvas","title":"Alice private canvas","revision":0,"nodes":[],"connections":[]}}`)
	res, data = call(http.MethodPut, base()+"/api/canvas-projects/alice-canvas", canvas, alice.cookie, alice.id, base())
	check(res, data, http.StatusOK)
	res, data = call(http.MethodGet, base()+"/api/canvas-projects/alice-canvas", nil, bob.cookie, bob.id, "")
	check(res, data, http.StatusNotFound)
	res, data = call(http.MethodGet, rt.BaseURL()+"/canvas-projects/alice-canvas", nil, nil, "", "")
	check(res, data, http.StatusNotFound)
	res, data = call(http.MethodPut, base()+"/api/canvas-projects/alice-canvas", canvas, bob.cookie, alice.id, base())
	check(res, data, http.StatusConflict)
	res, data = call(http.MethodPut, base()+"/api/canvas-projects/alice-canvas", canvas, alice.cookie, alice.id, "http://invalid.example")
	check(res, data, http.StatusForbidden)
	res, data = call(http.MethodPut, base()+"/api/canvas-projects/alice-canvas", canvas, alice.cookie, alice.id, "")
	check(res, data, http.StatusForbidden)
	for _, path := range []string{"/api/teams", "/api/settings/point-rates", "/api/settings/text-point-rates", "/api/assistant/host/config", "/api/agent-clients", "/api/ops/clients"} {
		res, data = call(http.MethodGet, base()+path, nil, alice.cookie, alice.id, "")
		check(res, data, http.StatusForbidden)
	}
	child := rt.personalWorkspaces.runtimes[alice.id]
	res, data = call(http.MethodGet, child.BaseURL()+"/workspace/bootstrap", nil, nil, "", "")
	if res.StatusCode != http.StatusUnauthorized && res.StatusCode != http.StatusForbidden {
		t.Fatalf("personal runtime exposed directly: %d %s", res.StatusCode, data)
	}
	client.CloseIdleConnections()
	if err := rt.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	rt = open()
	if got := bootstrap(alice); got != aliceWorkspace {
		t.Fatal("personal workspace id changed after restart")
	}
	res, data = call(http.MethodGet, base()+"/api/canvas-projects/alice-canvas", nil, alice.cookie, alice.id, "")
	check(res, data, http.StatusOK)
	if !strings.Contains(string(data), "Alice private canvas") {
		t.Fatal("personal canvas did not survive restart")
	}
	res, data = call(http.MethodGet, base()+"/api/canvas-projects/alice-canvas", nil, bob.cookie, bob.id, "")
	check(res, data, http.StatusNotFound)
	res, data = call(http.MethodGet, rt.BaseURL()+"/canvas-projects/owner-canvas", nil, nil, "", "")
	check(res, data, http.StatusOK)
	if !strings.Contains(string(data), "Owner preserved canvas") {
		t.Fatal("owner canvas did not survive restart")
	}
	res, data = call(http.MethodGet, base()+mediaPath+alice.id, nil, alice.cookie, "", "")
	check(res, data, http.StatusOK)
	if !bytes.Equal(data, picture.Bytes()) || res.Header.Get("Cache-Control") != "private, no-store" {
		t.Fatal("personal image did not survive restart privately")
	}
}

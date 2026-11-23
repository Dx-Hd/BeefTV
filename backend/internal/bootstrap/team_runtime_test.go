package bootstrap

import (
	"bytes"
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/json"
	"encoding/pem"
	"io"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"testing"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/team"
)

func TestTeamRuntimeSharesWorkspaceAndClosesBothListeners(t *testing.T) {
	webDir := t.TempDir()
	if err := os.Mkdir(filepath.Join(webDir, "static"), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(webDir, "team.html"), []byte("fixture"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(webDir, "index.html"), []byte("<html><head></head><body>personal fixture</body></html>"), 0600); err != nil {
		t.Fatal(err)
	}
	rt, err := Open(context.Background(), Config{Profile: ProfileServer, DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: webDir, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	client := &http.Client{Timeout: 3 * time.Second}
	t.Cleanup(client.CloseIdleConnections)
	call := func(method, url string, body []byte, token string) (int, []byte) {
		t.Helper()
		req, err := http.NewRequest(method, url, bytes.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		if len(body) > 0 {
			req.Header.Set("Content-Type", "application/json")
		}
		if token != "" {
			req.Header.Set("Authorization", "Bearer "+token)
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
		return res.StatusCode, data
	}
	memberURL := "http://" + rt.teamListener.Addr().String()
	ownerAddr, memberAddr := rt.listener.Addr().String(), rt.teamListener.Addr().String()
	entryStatus, entryBody := call(http.MethodGet, rt.BaseURL()+"/team-entry", nil, "")
	var entry struct {
		Data struct {
			Enabled       bool   `json:"enabled"`
			PageAvailable bool   `json:"pageAvailable"`
			LocalURL      string `json:"localUrl"`
		} `json:"data"`
	}
	if err := json.Unmarshal(entryBody, &entry); err != nil || entryStatus != http.StatusOK || !entry.Data.Enabled || !entry.Data.PageAvailable || entry.Data.LocalURL != memberURL+"/team" {
		t.Fatalf("team entry discovery: %d %s %v", entryStatus, entryBody, err)
	}
	for _, path := range []string{"/api/settings/point-rates", "/api/teams", "/api/workspace/bootstrap"} {
		if status, _ := call(http.MethodGet, memberURL+path, nil, ""); status != http.StatusUnauthorized {
			t.Fatalf("anonymous member listener exposes %s: %d", path, status)
		}
	}
	if status, _ := call(http.MethodGet, memberURL+"/api/team/me", nil, ""); status != http.StatusUnauthorized {
		t.Fatalf("anonymous member request: %d", status)
	}
	for _, request := range []struct{ method, path string }{
		{http.MethodGet, "/api/team/assistant/capabilities?canvasId=fixture"},
		{http.MethodGet, "/api/team/assistant/status?canvasId=fixture"},
		{http.MethodPost, "/api/team/assistant/turns/fixture/model/reserve"},
		{http.MethodPost, "/api/team/storyboard-generation/quote"},
		{http.MethodGet, "/api/team/storyboard-generation/by-operation/fixture"},
	} {
		if status, _ := call(request.method, memberURL+request.path, nil, ""); status != http.StatusUnauthorized {
			t.Fatalf("anonymous team route %s: %d", request.path, status)
		}
	}
	status, raw := call(http.MethodPost, rt.BaseURL()+"/teams", []byte(`{"name":"集成测试团队"}`), "")
	if status != http.StatusOK {
		t.Fatalf("create team: %d %s", status, raw)
	}
	var created struct {
		Data model.Team `json:"data"`
	}
	if err := json.Unmarshal(raw, &created); err != nil || created.Data.ID == "" {
		t.Fatalf("create team response: %s %v", raw, err)
	}
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	service := team.New(rt.db)
	principal := team.Principal{WorkspaceID: owner.ID}
	_, invitation, err := service.Invite(created.Data.ID, principal, team.RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	if _, _, err := service.GrantPoints(created.Data.ID, principal, "runtime-fixture", 405, ""); err != nil {
		t.Fatal(err)
	}
	join, _ := json.Marshal(map[string]string{"invitation": invitation, "login": "runtime-editor", "displayName": "测试编辑", "password": "fixture-password"})
	status, raw = call(http.MethodPost, memberURL+"/api/team/join", join, "")
	if status != http.StatusOK {
		t.Fatalf("member join: %d %s", status, raw)
	}
	var joined struct {
		Data struct {
			Session string `json:"session"`
		} `json:"data"`
	}
	if err := json.Unmarshal(raw, &joined); err != nil || joined.Data.Session == "" {
		t.Fatalf("join response: %s %v", raw, err)
	}
	status, raw = call(http.MethodGet, memberURL+"/api/team/points", nil, joined.Data.Session)
	if status != http.StatusOK || !bytes.Contains(raw, []byte(`"balance":405`)) {
		t.Fatalf("shared point account: %d %s", status, raw)
	}
	canvasBody := []byte(`{"document":{"id":"assistant-fixture","title":"助手画布","revision":0,"nodes":[],"connections":[]}}`)
	if status, raw := call(http.MethodPost, memberURL+"/api/team/canvases", canvasBody, joined.Data.Session); status != http.StatusOK {
		t.Fatalf("create assistant canvas: %d %s", status, raw)
	}
	status, raw = call(http.MethodGet, memberURL+"/api/team/assistant/capabilities?canvasId=assistant-fixture", nil, joined.Data.Session)
	if status != http.StatusOK || !bytes.Contains(raw, []byte(`"canvasId":"assistant-fixture"`)) {
		t.Fatalf("team assistant capabilities: %d %s", status, raw)
	}
	status, raw = call(http.MethodGet, rt.BaseURL()+"/teams/"+created.Data.ID+"/members", nil, "")
	if status != http.StatusOK || !bytes.Contains(raw, []byte("runtime-editor")) {
		t.Fatalf("shared member list: %d %s", status, raw)
	}
	client.CloseIdleConnections()
	if err := rt.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	for _, addr := range []string{ownerAddr, memberAddr} {
		conn, err := net.DialTimeout("tcp", addr, time.Second)
		if err == nil {
			_ = conn.Close()
			t.Fatalf("listener still open: %s", addr)
		}
	}
	select {
	case err, ok := <-rt.Errors():
		if ok {
			t.Fatalf("unexpected server error: %v", err)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("server error channel did not close")
	}
}

func TestTeamRuntimeReconcilesWithoutMemberRequests(t *testing.T) {
	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	service := team.New(rt.db)
	group, err := service.Create(owner.ID, "后台核对测试")
	if err != nil {
		t.Fatal(err)
	}
	task := model.Task{ID: "background-task", UserID: group.ID, Status: model.TaskStatusSucceeded, RouteRun: 1}
	if err := rt.db.Create(&task).Error; err != nil {
		t.Fatal(err)
	}
	charge := model.TeamGenerationCharge{ID: "background-charge", TeamID: group.ID, MemberID: "member", OperationID: "op", RequestHash: "fixture", CanvasID: "canvas", NodeID: "node", TaskID: task.ID, RouteRun: 1, Status: "reserved", ModelKey: "c::m", Resolution: "720p", DurationMs: 1000, Points: 10}
	if err := rt.db.Create(&charge).Error; err != nil {
		t.Fatal(err)
	}
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	deadline := time.NewTimer(5 * time.Second)
	defer deadline.Stop()
	ticker := time.NewTicker(20 * time.Millisecond)
	defer ticker.Stop()
	for {
		if err := rt.db.First(&charge, "id = ?", charge.ID).Error; err != nil {
			t.Fatal(err)
		}
		if charge.Status == "settled" {
			break
		}
		select {
		case <-deadline.C:
			t.Fatalf("background reconciliation did not run: %+v", charge)
		case <-ticker.C:
		}
	}
	if err := rt.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	select {
	case <-rt.teamReconcileDone:
	default:
		t.Fatal("background reconciliation remained active after close")
	}
}

func TestTeamRuntimeTLSAndRemoteBoundary(t *testing.T) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		t.Fatal(err)
	}
	template := &x509.Certificate{SerialNumber: big.NewInt(1), Subject: pkix.Name{CommonName: "isolated fixture"}, NotBefore: time.Now().Add(-time.Minute), NotAfter: time.Now().Add(time.Hour), IPAddresses: []net.IP{net.ParseIP("127.0.0.1")}, KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}, BasicConstraintsValid: true, IsCA: true}
	der, err := x509.CreateCertificate(rand.Reader, template, template, &key.PublicKey, key)
	if err != nil {
		t.Fatal(err)
	}
	keyBytes, err := x509.MarshalECPrivateKey(key)
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	certFile, keyFile := filepath.Join(dir, "fixture.crt"), filepath.Join(dir, "fixture.key")
	certPEM := pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der})
	if err := os.WriteFile(certFile, certPEM, 0600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(keyFile, pem.EncodeToMemory(&pem.Block{Type: "EC PRIVATE KEY", Bytes: keyBytes}), 0600); err != nil {
		t.Fatal(err)
	}
	for _, cfg := range []Config{
		{TeamListenAddr: "0.0.0.0:0"},
		{TeamListenAddr: "127.0.0.1:0", TeamTLSCertFile: certFile},
		{TeamListenAddr: "127.0.0.1:0", TeamTLSCertFile: certFile, TeamTLSKeyFile: certFile},
		{ListenAddr: "0.0.0.0:0", TeamListenAddr: "0.0.0.0:0", TeamTLSCertFile: certFile, TeamTLSKeyFile: keyFile},
	} {
		cfg.DataDir, cfg.AutoMigrate = t.TempDir(), true
		if rt, err := Open(context.Background(), cfg); err == nil {
			_ = rt.Close(context.Background())
			t.Fatalf("unsafe team transport accepted: %+v", cfg)
		}
	}
	remote, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "0.0.0.0:0", TeamTLSCertFile: certFile, TeamTLSKeyFile: keyFile, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatalf("remote TLS configuration rejected: %v", err)
	}
	if err := remote.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamTLSCertFile: certFile, TeamTLSKeyFile: keyFile, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	pool := x509.NewCertPool()
	if !pool.AppendCertsFromPEM(certPEM) {
		t.Fatal("failed to trust fixture certificate")
	}
	transport := &http.Transport{TLSClientConfig: &tls.Config{RootCAs: pool, MinVersion: tls.VersionTLS12}}
	t.Cleanup(transport.CloseIdleConnections)
	client := &http.Client{Transport: transport, Timeout: 3 * time.Second}
	for _, item := range []struct {
		path string
		want int
	}{{"/api/team/me", http.StatusUnauthorized}, {"/api/settings/point-rates", http.StatusNotFound}} {
		response, err := client.Get("https://" + rt.teamListener.Addr().String() + item.path)
		if err != nil {
			t.Fatal(err)
		}
		_ = response.Body.Close()
		if response.StatusCode != item.want {
			t.Fatalf("TLS path %s returned %d", item.path, response.StatusCode)
		}
	}
	transport.CloseIdleConnections()
	if err := rt.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
}

func TestTeamRuntimeRejectsNonLoopbackAndCleansUpFailedBind(t *testing.T) {
	for _, addr := range []string{"0.0.0.0:8081", "example.invalid:8081", ":8081", "bad-address"} {
		if rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), TeamListenAddr: addr, AutoMigrate: true}); err == nil {
			_ = rt.Close(context.Background())
			t.Fatalf("accepted non-loopback address %q", addr)
		}
	}
	occupied, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer occupied.Close()
	owner, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	ownerAddr := owner.Addr().String()
	_ = owner.Close()
	rt, err := Open(context.Background(), Config{DataDir: t.TempDir(), ListenAddr: ownerAddr, TeamListenAddr: occupied.Addr().String(), AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = rt.Close(context.Background()) })
	if err := rt.Start(); err == nil {
		t.Fatal("expected busy member port to fail")
	}
	available, err := net.Listen("tcp", ownerAddr)
	if err != nil {
		t.Fatalf("owner listener was not released: %v", err)
	}
	_ = available.Close()
	_ = occupied.Close()
	if err := rt.Start(); err != nil {
		t.Fatalf("runtime could not start after failed bind: %v", err)
	}
	if err := rt.Close(context.Background()); err != nil {
		t.Fatal(err)
	}
}

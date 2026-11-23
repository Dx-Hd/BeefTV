package handler

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/gin-gonic/gin"

	"infinite-canvas/backend/internal/agentops"
	"infinite-canvas/backend/internal/model"
)

func TestTrustedDesktopUICanCommitDocument(t *testing.T) {
	env := newAssistantTestEnv(t, nil)
	trust := func(r *http.Request) bool {
		return r.Header.Get("X-Desktop-Token") == "launch" && r.Header.Get("X-Beeftv-UI-Bootstrap") == "ui"
	}
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{DesktopTrust: trust}))
	api := router.Group("/api")
	RegisterAgentOpsRoutes(api, env.service, agentops.NewStore(env.service.Database()), env.clients)

	code, body := postOps(t, router, "canvas.document.commit", "ui-doc-1", map[string]string{
		"X-Desktop-Token": "launch", "X-Beeftv-UI-Bootstrap": "ui",
	}, `{"canvasId":"`+env.canvasID+`","expectedRevision":1,"document":{"title":"桌面提交","nodes":[{"id":"n1","type":"text","title":"桌面"}],"connections":[]}}`)
	if code != http.StatusOK {
		t.Fatalf("受信任桌面 UI 提交失败: %d %s", code, body)
	}
	var envelope struct {
		Data struct {
			Caller   string `json:"caller"`
			Revision int64  `json:"revision"`
			Replayed bool   `json:"replayed"`
			OpID     string `json:"opId"`
		} `json:"data"`
	}
	if err := json.Unmarshal([]byte(body), &envelope); err != nil {
		t.Fatal(err)
	}
	if envelope.Data.Caller != string(agentops.CallerManual) || envelope.Data.Replayed || envelope.Data.OpID != "ui-doc-1" {
		t.Fatalf("手工写入应可观察为 caller=manual: %s", body)
	}
	var receipts int64
	if err := env.service.Database().Model(&model.AgentOpRecord{}).Where("op_id = ?", "ui-doc-1").Count(&receipts).Error; err != nil {
		t.Fatal(err)
	}
	if receipts != 1 {
		t.Fatalf("回执数 = %d", receipts)
	}

	untrusted, untrustedBody := postOps(t, router, "canvas.document.commit", "loopback-doc", map[string]string{},
		`{"canvasId":"`+env.canvasID+`","expectedRevision":2,"document":{"title":"未授权"}}`)
	if untrusted != http.StatusForbidden {
		t.Fatalf("未授信 loopback 不得写: %d %s", untrusted, untrustedBody)
	}

	hostCode, hostBody := postOps(t, env.router, "canvas.document.commit", "host-doc", map[string]string{
		"X-Beeftv-Agent-Token": assistantTestHostToken,
	}, `{"canvasId":"`+env.canvasID+`","expectedRevision":2,"document":{"title":"宿主整页"}}`)
	if hostCode != http.StatusForbidden {
		t.Fatalf("宿主不得整页提交: %d %s", hostCode, hostBody)
	}

	reg, token, err := env.clients.RegisterKind("codex", "readonly", agentops.ClientReadOnly)
	if err != nil {
		t.Fatal(err)
	}
	roCode, roBody := postOps(t, env.router, "canvas.document.commit", "ro-doc", map[string]string{
		"X-Beeftv-Client": reg.ID, "Authorization": "Bearer " + token,
	}, `{"canvasId":"`+env.canvasID+`","expectedRevision":2,"document":{"title":"只读"}}`)
	if roCode != http.StatusForbidden {
		t.Fatalf("只读客户端不得整页提交: %d %s", roCode, roBody)
	}
}

func TestDevelopmentUICanCommitDocument(t *testing.T) {
	t.Setenv("BEEFTV_UI_BOOTSTRAP", "1")
	t.Setenv("BEEFTV_ALLOWED_ORIGINS", "http://127.0.0.1:3000")
	env := newAssistantTestEnv(t, nil)
	router := gin.New()
	router.Use(RuntimeDependenciesMiddleware(RuntimeDependencies{}))
	RegisterAgentOpsRoutes(router.Group("/api"), env.service, agentops.NewStore(env.service.Database()), env.clients)
	params := `{"canvasId":"` + env.canvasID + `","expectedRevision":1,"document":{"title":"浏览器保存","nodes":[{"id":"n1","type":"text","title":"保留草稿"}],"connections":[]}}`
	for attempt := 0; attempt < 2; attempt++ {
		code, body := postOps(t, router, "canvas.document.commit", "development-doc", map[string]string{"Origin": "http://127.0.0.1:3000"}, params)
		if code != http.StatusOK {
			t.Fatalf("development UI commit: %d %s", code, body)
		}
		var envelope struct {
			Data struct {
				Caller   string `json:"caller"`
				Revision int64  `json:"revision"`
				Replayed bool   `json:"replayed"`
			} `json:"data"`
		}
		if err := json.Unmarshal([]byte(body), &envelope); err != nil {
			t.Fatal(err)
		}
		if envelope.Data.Caller != string(agentops.CallerManual) || envelope.Data.Revision != 2 || envelope.Data.Replayed != (attempt == 1) {
			t.Fatalf("unexpected development UI receipt: %s", body)
		}
	}
	request := httptest.NewRequest(http.MethodGet, "http://127.0.0.1:18090/api/ops/external-writes?canvasId="+env.canvasID, nil)
	request.RemoteAddr = "127.0.0.1:12345"
	request.Header.Set("Sec-Fetch-Site", "same-origin")
	request.Header.Set("Referer", "http://127.0.0.1:3000/canvas/"+env.canvasID)
	response := httptest.NewRecorder()
	router.ServeHTTP(response, request)
	if response.Code != http.StatusOK {
		t.Fatalf("development UI read: %d %s", response.Code, response.Body.String())
	}
	reg, token, err := env.clients.RegisterKind("codex", "readonly-development", agentops.ClientReadOnly)
	if err != nil {
		t.Fatal(err)
	}
	for name, headers := range map[string]map[string]string{
		"readonly": {"Origin": "http://127.0.0.1:3000", "X-Beeftv-Client": reg.ID, "Authorization": "Bearer " + token},
		"unknown":  {"Origin": "http://127.0.0.1:3000", "X-Beeftv-Client": "unknown", "Authorization": "Bearer invalid"},
	} {
		code, body := postOps(t, router, "canvas.document.commit", "rejected-"+name, headers, params)
		if code != http.StatusForbidden {
			t.Fatalf("%s client escaped development UI boundary: %d %s", name, code, body)
		}
	}
}

func TestDevelopmentUITrustRequiresExplicitBootstrapAndBrowserOrigin(t *testing.T) {
	gin.SetMode(gin.TestMode)
	t.Setenv("BEEFTV_ALLOWED_ORIGINS", "http://127.0.0.1:3000")
	cases := []struct {
		name      string
		bootstrap string
		method    string
		origin    string
		fetchSite string
		referer   string
		remote    string
		desktop   bool
		want      bool
	}{
		{name: "bootstrap disabled", origin: "http://127.0.0.1:3000"},
		{name: "bootstrap must be explicit", bootstrap: "true", origin: "http://127.0.0.1:3000"},
		{name: "allowed browser origin", bootstrap: "1", origin: "http://127.0.0.1:3000", want: true},
		{name: "same browser origin", bootstrap: "1", origin: "http://127.0.0.1:18090", want: true},
		{name: "other loopback port", bootstrap: "1", origin: "http://127.0.0.1:3999"},
		{name: "foreign origin", bootstrap: "1", origin: "https://attacker.example"},
		{name: "opaque origin", bootstrap: "1", origin: "null"},
		{name: "bare loopback write", bootstrap: "1"},
		{name: "bare loopback read", bootstrap: "1", method: http.MethodGet},
		{name: "same origin read", bootstrap: "1", method: http.MethodGet, fetchSite: "same-origin", referer: "http://127.0.0.1:3000/canvas/test", want: true},
		{name: "cross site read", bootstrap: "1", method: http.MethodGet, fetchSite: "cross-site", referer: "http://127.0.0.1:3000/canvas/test"},
		{name: "other loopback read", bootstrap: "1", method: http.MethodGet, fetchSite: "same-origin", referer: "http://127.0.0.1:3999/canvas/test"},
		{name: "missing read referer", bootstrap: "1", method: http.MethodGet, fetchSite: "same-origin"},
		{name: "referer cannot authorize write", bootstrap: "1", fetchSite: "same-origin", referer: "http://127.0.0.1:3000/canvas/test"},
		{name: "non loopback remote", bootstrap: "1", origin: "http://127.0.0.1:3000", remote: "10.0.0.2:12345"},
		{name: "desktop trust cannot be bypassed", bootstrap: "1", origin: "http://127.0.0.1:3000", desktop: true},
	}
	for _, item := range cases {
		t.Run(item.name, func(t *testing.T) {
			t.Setenv("BEEFTV_UI_BOOTSTRAP", item.bootstrap)
			dependencies := RuntimeDependencies{}
			if item.desktop {
				dependencies.DesktopTrust = func(*http.Request) bool { return false }
			}
			router := gin.New()
			router.Use(RuntimeDependenciesMiddleware(dependencies))
			router.Any("/api/ops", func(c *gin.Context) {
				if trustedDesktopUI(c) {
					c.Status(http.StatusNoContent)
					return
				}
				c.Status(http.StatusForbidden)
			})
			method := item.method
			if method == "" {
				method = http.MethodPost
			}
			request := httptest.NewRequest(method, "http://127.0.0.1:18090/api/ops", nil)
			request.RemoteAddr = "127.0.0.1:12345"
			if item.remote != "" {
				request.RemoteAddr = item.remote
			}
			request.Header.Set("Origin", item.origin)
			request.Header.Set("Sec-Fetch-Site", item.fetchSite)
			request.Header.Set("Referer", item.referer)
			response := httptest.NewRecorder()
			router.ServeHTTP(response, request)
			if (response.Code == http.StatusNoContent) != item.want {
				t.Fatalf("status=%d allowed=%v", response.Code, item.want)
			}
		})
	}
}

func postOps(t *testing.T, router http.Handler, op, opID string, headers map[string]string, params string) (int, string) {
	t.Helper()
	body := `{"opId":` + strconvQuote(opID) + `,"params":` + params + `}`
	request := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:18090/api/ops/"+op, strings.NewReader(body))
	request.Host = "127.0.0.1:18090"
	request.RemoteAddr = "127.0.0.1:12345"
	request.Header.Set("Content-Type", "application/json")
	for key, value := range headers {
		request.Header.Set(key, value)
	}
	recorder := httptest.NewRecorder()
	router.ServeHTTP(recorder, request)
	return recorder.Code, recorder.Body.String()
}

func strconvQuote(value string) string {
	encoded, _ := json.Marshal(value)
	return string(encoded)
}

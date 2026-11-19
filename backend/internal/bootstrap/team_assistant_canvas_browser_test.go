package bootstrap

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/agentops"
	"infinite-canvas/backend/internal/assistant"
	"infinite-canvas/backend/internal/assistantruntime"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func TestTeamAssistantCanvasProductionBrowser(t *testing.T) {
	gin.SetMode(gin.TestMode)
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("node is required for the isolated browser test")
	}
	for _, key := range []string{"BEEFTV_AGENT_HOST_TOKEN", "BEEFTV_AGENT_API_KEY", "BEEFTV_AGENT_BASE_URL", "BEEFTV_AGENT_MODEL", "BEEFTV_AGENT_PROTOCOL"} {
		t.Setenv(key, "")
	}
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	pluginDir, err := filepath.Abs(filepath.Join("..", "..", "..", "plugin-packages"))
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", pluginDir)
	webDir, err := filepath.Abs(filepath.Join("..", "..", "..", "web"))
	if err != nil {
		t.Fatal(err)
	}
	hostEntry, err := filepath.Abs(filepath.Join("..", "..", "..", "agent-host", "server.mjs"))
	if err != nil {
		t.Fatal(err)
	}

	var pngBuffer bytes.Buffer
	pixel := image.NewNRGBA(image.Rect(0, 0, 1, 1))
	pixel.SetNRGBA(0, 0, color.NRGBA{R: 32, G: 80, B: 160, A: 255})
	if err := png.Encode(&pngBuffer, pixel); err != nil {
		t.Fatal(err)
	}
	picture := pngBuffer.Bytes()
	audio := make([]byte, 44+16000)
	copy(audio[:4], "RIFF")
	binary.LittleEndian.PutUint32(audio[4:8], uint32(len(audio)-8))
	copy(audio[8:16], "WAVEfmt ")
	binary.LittleEndian.PutUint32(audio[16:20], 16)
	binary.LittleEndian.PutUint16(audio[20:22], 1)
	binary.LittleEndian.PutUint16(audio[22:24], 1)
	binary.LittleEndian.PutUint32(audio[24:28], 8000)
	binary.LittleEndian.PutUint32(audio[28:32], 16000)
	binary.LittleEndian.PutUint16(audio[32:34], 2)
	binary.LittleEndian.PutUint16(audio[34:36], 16)
	copy(audio[36:40], "data")
	binary.LittleEndian.PutUint32(audio[40:44], uint32(len(audio)-44))
	audioSegment := append([]byte(nil), audio[:44]...)
	audioSegment = append(audioSegment, audio[44+3200:44+12800]...)
	binary.LittleEndian.PutUint32(audioSegment[4:8], uint32(len(audioSegment)-8))
	binary.LittleEndian.PutUint32(audioSegment[40:44], uint32(len(audioSegment)-44))
	var calls atomic.Int32
	var workspace *team.CanvasWorkspace
	var editorToken string
	modelEntered := make(chan struct{})
	modelRelease := make(chan struct{})
	var releaseOnce sync.Once
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodPost || r.URL.Path != "/v1/chat/completions" {
			t.Errorf("unexpected synthetic model request: %s %s", r.Method, r.URL.Path)
			w.WriteHeader(http.StatusNotFound)
			return
		}
		var request map[string]any
		if err := json.NewDecoder(r.Body).Decode(&request); err != nil || (request["model"] != "model" && request["model"] != "gemini-fixture") {
			t.Error("unexpected synthetic model payload")
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		call := calls.Add(1)
		w.Header().Set("Content-Type", "text/event-stream")
		if call == 1 {
			close(modelEntered)
			select {
			case <-modelRelease:
			case <-r.Context().Done():
				return
			}
			revision, err := workspace.CanvasRevision(editorToken, "assistant-browser-canvas")
			if err != nil {
				t.Error(err)
				return
			}
			arguments, _ := json.Marshal(map[string]any{"canvasId": "assistant-browser-canvas", "expectedRevision": revision,
				"nodes": []any{map[string]any{"title": "助手测试节点", "type": "text"}}})
			chunk, _ := json.Marshal(map[string]any{"id": "fixture", "object": "chat.completion.chunk", "model": "model", "choices": []any{map[string]any{
				"index": 0, "delta": map[string]any{"role": "assistant", "tool_calls": []any{map[string]any{"index": 0, "id": "write-one", "type": "function", "function": map[string]string{"name": "canvas_nodes_create", "arguments": string(arguments)}}}}, "finish_reason": nil,
			}}})
			_, _ = io.WriteString(w, "data: "+string(chunk)+"\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n")
			return
		}
		if call != 2 && call != 3 && call != 4 && call != 5 && call != 6 {
			t.Errorf("unexpected synthetic model call %d", call)
		}
		answer := "编辑助手完成"
		if call == 3 || call == 4 {
			payload, _ := json.Marshal(request["messages"])
			if !strings.Contains(string(payload), "data:image/png;base64,"+base64.StdEncoding.EncodeToString(picture)) {
				t.Errorf("synthetic image was not delivered to the model")
			}
			answer = "图片助手完成"
			if call == 4 {
				answer = "画布图片助手完成"
			}
		}
		if call == 5 {
			payload, _ := json.Marshal(request["messages"])
			if request["model"] != "gemini-fixture" || !strings.Contains(string(payload), `"type":"input_audio"`) || !strings.Contains(string(payload), base64.StdEncoding.EncodeToString(audioSegment)) {
				t.Errorf("synthetic audio was not delivered to the model")
			}
			answer = "音频助手完成"
		}
		if call == 6 {
			answer = "管理员助手完成"
		}
		chunk, _ := json.Marshal(map[string]any{"id": "fixture", "object": "chat.completion.chunk", "model": "model", "choices": []any{map[string]any{"index": 0, "delta": map[string]any{"role": "assistant", "content": answer}, "finish_reason": nil}}})
		_, _ = io.WriteString(w, "data: "+string(chunk)+"\n\ndata: {\"id\":\"fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n")
	}))
	t.Cleanup(func() { releaseOnce.Do(func() { close(modelRelease) }); upstream.Close() })

	teamWeb := t.TempDir()
	if err := os.Mkdir(filepath.Join(teamWeb, "static"), 0700); err != nil {
		t.Fatal(err)
	}
	for name, contents := range map[string]string{"team.html": "<html>fixture</html>", "index.html": "<html><head></head><body>fixture</body></html>"} {
		if err := os.WriteFile(filepath.Join(teamWeb, name), []byte(contents), 0600); err != nil {
			t.Fatal(err)
		}
	}
	dataDir := t.TempDir()
	rt, err := Open(context.Background(), Config{Profile: ProfileServer, DataDir: dataDir, ListenAddr: "127.0.0.1:0", TeamListenAddr: "127.0.0.1:0", TeamWebDir: teamWeb, AutoMigrate: true, ShutdownTimeout: 5 * time.Second})
	if err != nil {
		t.Fatal(err)
	}
	rt.personalChild = true
	t.Cleanup(func() {
		releaseOnce.Do(func() { close(modelRelease) })
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		if err := rt.Close(ctx); err != nil {
			t.Errorf("close synthetic runtime: %v", err)
		}
	})
	if err := rt.assistantHost.WriteConfig(assistantruntime.HostConfig{HostCommand: node, HostArgs: []string{hostEntry}}); err != nil {
		t.Fatal(err)
	}
	owner, err := rt.service.LocalWorkspaceOwner()
	if err != nil {
		t.Fatal(err)
	}
	members := team.New(rt.db)
	group, err := members.Create(owner.ID, "助手浏览器团队")
	if err != nil {
		t.Fatal(err)
	}
	principal := team.Principal{WorkspaceID: owner.ID}
	if _, _, err := members.GrantPoints(group.ID, principal, "assistant-fixture", 200, ""); err != nil {
		t.Fatal(err)
	}
	tokens := map[string]string{}
	for _, role := range []string{team.RoleAdmin, team.RoleEditor, team.RoleViewer} {
		_, invite, err := members.Invite(group.ID, principal, role, time.Now().Add(time.Hour))
		if err != nil {
			t.Fatal(err)
		}
		_, token, err := members.Join(invite, "assistant-"+role, "测试"+role, "fixture-password")
		if err != nil {
			t.Fatal(err)
		}
		tokens[role] = token
	}
	editorToken = tokens[team.RoleEditor]
	config, _ := json.Marshal(map[string]any{"textModel": "fixture::model", "channels": []any{map[string]any{
		"id": "fixture", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-key", "apiFormat": "openai",
		"models": []string{"model", "gemini-fixture"}, "modelProfiles": []any{map[string]any{"model": "model", "capability": "text", "protocol": "chat-completion"}, map[string]any{"model": "gemini-fixture", "capability": "text", "protocol": "chat-completion"}},
	}}})
	if err := rt.service.SaveLocalModelConfig(config); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(rt.db).SaveTextRates(0, []points.TextRate{{ModelKey: "fixture::model", PointsPerCall: 7, MaxOutputTokens: 80}, {ModelKey: "fixture::gemini-fixture", PointsPerCall: 7, MaxOutputTokens: 80}}, owner.ID); err != nil {
		t.Fatal(err)
	}
	workspace = team.NewCanvasWorkspace(rt.db, rt.service.CanvasService(), rt.service.ResourceService(), rt.service)
	resource, err := rt.service.ResourceService().UploadLocalFile(group.ID, "canvas.png", int64(len(picture)), "image", 1, 1, 0, bytes.NewReader(picture))
	if err != nil {
		t.Fatal(err)
	}
	assetDocument, _ := json.Marshal(map[string]any{"id": "synthetic-canvas-asset", "kind": "image", "title": "合成画布图片", "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + resource.ID, "width": 1, "height": 1, "bytes": len(picture), "mimeType": "image/png"}})
	if _, err := workspace.CreateAsset(editorToken, assetDocument); err != nil {
		t.Fatal(err)
	}
	canvasDocument, _ := json.Marshal(map[string]any{"id": "assistant-browser-canvas", "title": "助手团队画布", "revision": 0, "nodes": []any{map[string]any{
		"id": "synthetic-image", "type": "image", "title": "合成画布图片", "position": map[string]int{"x": 50, "y": 50}, "width": 180, "height": 180,
		"metadata": map[string]any{"storageKey": "resource:" + resource.ID, "assetId": "synthetic-canvas-asset", "content": "/api/team/resources/" + resource.ID + "/file"},
	}}, "connections": []any{}})
	if _, err := workspace.CreateCanvas(editorToken, canvasDocument); err != nil {
		t.Fatal(err)
	}
	ownerToken, err := agentops.EnsureOwnerToken(dataDir)
	if err != nil {
		t.Fatal(err)
	}
	fixtureKey := "synthetic-browser-fixture"
	teamHandler := rt.teamHandler
	rt.teamHandler = http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.HasPrefix(r.URL.Path, "/__fixture__/") {
			teamHandler.ServeHTTP(w, r)
			return
		}
		if r.Header.Get("X-Assistant-Fixture") != fixtureKey {
			w.WriteHeader(http.StatusForbidden)
			return
		}
		switch r.URL.Path {
		case "/__fixture__/snapshot":
			var count int64
			var account model.TeamPointAccount
			if rt.db.Model(&model.TeamGenerationCharge{}).Where("team_id = ?", group.ID).Count(&count).Error != nil || rt.db.First(&account, "team_id = ?", group.ID).Error != nil {
				w.WriteHeader(http.StatusInternalServerError)
				return
			}
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"calls": calls.Load(), "charges": count, "balance": account.Balance})
		case "/__fixture__/stop":
			request := httptest.NewRequest(http.MethodPost, "http://127.0.0.1:18090/api/assistant/host/stop", nil)
			request.Host, request.RemoteAddr = "127.0.0.1:18090", "127.0.0.1:12345"
			request.Header.Set("X-Beeftv-Owner", ownerToken)
			recorder := httptest.NewRecorder()
			rt.handler.ServeHTTP(recorder, request)
			w.Header().Set("Content-Type", "application/json")
			w.WriteHeader(recorder.Code)
			_, _ = w.Write(recorder.Body.Bytes())
		case "/__fixture__/release-model":
			releaseOnce.Do(func() { close(modelRelease) })
			w.WriteHeader(http.StatusNoContent)
		default:
			w.WriteHeader(http.StatusNotFound)
		}
	})
	if err := rt.Start(); err != nil {
		t.Fatal(err)
	}
	provider := assistant.Provider{Model: "synthetic-personal", BaseURL: upstream.URL + "/v1", APIKey: "fixture-personal-key", Protocol: "chat-completion"}
	if err := rt.assistantHost.Launch(provider, rt.BaseURL(), ""); err != nil {
		t.Fatal(err)
	}
	personalRequest, err := rt.assistantHost.NewChildRequest(context.Background(), http.MethodPost, "/sessions", strings.NewReader(`{"canvasId":"assistant-browser-canvas"}`))
	if err != nil {
		t.Fatal(err)
	}
	personalRequest.Header.Set("Content-Type", "application/json")
	personalResponse, err := (&http.Client{Timeout: 10 * time.Second}).Do(personalRequest)
	if err != nil {
		t.Fatal(err)
	}
	var personalSession struct {
		SessionID string `json:"sessionId"`
	}
	if err := json.NewDecoder(personalResponse.Body).Decode(&personalSession); err != nil || personalResponse.StatusCode != http.StatusOK || personalSession.SessionID == "" {
		personalResponse.Body.Close()
		t.Fatalf("synthetic personal session unavailable: %+v %v", personalSession, err)
	}
	personalResponse.Body.Close()
	initialPID := rt.assistantHost.PID()

	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	port := listener.Addr().(*net.TCPAddr).Port
	_ = listener.Close()
	origin := fmt.Sprintf("http://127.0.0.1:%d", port)
	temp := t.TempDir()
	viteLog, err := os.Create(filepath.Join(temp, "vite.log"))
	if err != nil {
		t.Fatal(err)
	}
	viteCtx, cancelVite := context.WithCancel(context.Background())
	vite := exec.CommandContext(viteCtx, node, "node_modules/vite/bin/vite.js", "--config", "test/fixtures/team-assistant-vite.config.mjs", "--configLoader", "native", "--port", fmt.Sprint(port), "--strictPort")
	vite.Dir = webDir
	vite.Env = []string{"SystemRoot=C:\\Windows", "PATH=" + filepath.Dir(node), "TEMP=" + temp, "TMP=" + temp, "NO_COLOR=1", "TEAM_ASSISTANT_TEST_BACKEND=http://" + rt.teamListener.Addr().String(), "TEAM_ASSISTANT_TEST_CACHE=" + filepath.Join(temp, "vite-cache")}
	vite.Stdout, vite.Stderr = viteLog, viteLog
	if err := vite.Start(); err != nil {
		t.Fatal(err)
	}
	viteDone := make(chan error, 1)
	go func() { viteDone <- vite.Wait() }()
	t.Cleanup(func() { cancelVite(); <-viteDone; _ = viteLog.Close() })
	client := &http.Client{Timeout: time.Second, Transport: &http.Transport{Proxy: nil}}
	defer client.CloseIdleConnections()
	deadline := time.After(30 * time.Second)
	ticker := time.NewTicker(100 * time.Millisecond)
	defer ticker.Stop()
ready:
	for {
		select {
		case <-deadline:
			t.Fatal("synthetic Vite server did not start")
		case <-ticker.C:
			response, err := client.Get(origin + "/team.html")
			if err == nil {
				response.Body.Close()
				if response.StatusCode == http.StatusOK {
					break ready
				}
			}
		}
	}
	input, _ := json.Marshal(map[string]string{"origin": origin, "teamId": group.ID, "editorToken": tokens[team.RoleEditor], "adminToken": tokens[team.RoleAdmin], "viewerToken": tokens[team.RoleViewer], "personalSession": personalSession.SessionID, "fixtureKey": fixtureKey, "png": base64.StdEncoding.EncodeToString(picture), "wav": base64.StdEncoding.EncodeToString(audio)})
	ctx, cancel := context.WithTimeout(context.Background(), 180*time.Second)
	defer cancel()
	browser := exec.CommandContext(ctx, node, "test/fixtures/team-assistant-real-canvas-driver.mjs")
	browser.Dir = webDir
	browser.Env = []string{"SystemRoot=C:\\Windows", "PATH=" + filepath.Dir(node), "TEMP=" + temp, "TMP=" + temp, "NO_COLOR=1"}
	browser.Stdin = bytes.NewReader(input)
	if output, err := browser.CombinedOutput(); err != nil {
		t.Fatalf("real canvas browser: %v\n%s", err, output)
	}
	select {
	case <-modelEntered:
	default:
		t.Fatal("synthetic model was not entered")
	}
	if calls.Load() != 6 || rt.assistantHost.PID() != initialPID {
		t.Fatalf("unexpected model calls or host restart: calls=%d", calls.Load())
	}
	var charges []model.TeamGenerationCharge
	if err := rt.db.Where("team_id = ?", group.ID).Find(&charges).Error; err != nil || len(charges) != 6 {
		t.Fatalf("synthetic team charges: %d %v", len(charges), err)
	}
	for _, charge := range charges {
		if charge.Status != "settled" || charge.Points != 7 {
			t.Fatalf("synthetic team charge: %s %d", charge.Status, charge.Points)
		}
	}
	document, err := workspace.Canvas(editorToken, "assistant-browser-canvas")
	if err != nil || strings.Count(string(document), "助手测试节点") != 1 {
		t.Fatalf("synthetic canvas write did not occur exactly once: %v", err)
	}
	personalHistory, err := rt.assistantHost.NewChildRequest(context.Background(), http.MethodGet, "/history?canvasId=assistant-browser-canvas&sessionId="+personalSession.SessionID, nil)
	if err != nil {
		t.Fatal(err)
	}
	response, err := client.Do(personalHistory)
	if err != nil {
		t.Fatal(err)
	}
	var history struct {
		SessionID string            `json:"sessionId"`
		Turns     []json.RawMessage `json:"turns"`
	}
	if err := json.NewDecoder(response.Body).Decode(&history); err != nil || response.StatusCode != http.StatusOK || history.SessionID != personalSession.SessionID || len(history.Turns) != 0 {
		response.Body.Close()
		t.Fatalf("personal session crossed team scope: %v", err)
	}
	response.Body.Close()
}

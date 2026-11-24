package team

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"strings"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"infinite-canvas/backend/internal/app"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/points"
	"infinite-canvas/backend/internal/referencestorage"
	"infinite-canvas/backend/internal/repository"
)

func TestTeamNewAPIVideoReferencesReachProviderInOrder(t *testing.T) {
	plugins, err := filepath.Abs("../../../plugin-packages")
	if err != nil {
		t.Fatal(err)
	}
	t.Setenv("CANVAS_OFFICIAL_PLUGIN_DIR", plugins)
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	movie, err := os.ReadFile("../app/testdata/reference-fragmented-30fps.mp4")
	if err != nil {
		t.Fatal(err)
	}

	teams, db, group, owner := fixture(t)
	_, invite, err := teams.Invite(group.ID, owner, RoleEditor, time.Now().Add(time.Hour))
	if err != nil {
		t.Fatal(err)
	}
	member, token, err := teams.Join(invite, "editor", "editor", "local-test-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	svc := app.NewLocal(repository.New(db), t.TempDir())
	t.Cleanup(func() { _ = svc.Close() })
	workspace := NewCanvasWorkspace(db, svc.CanvasService(), svc.ResourceService(), svc)
	nodes := []map[string]any{}
	var objects sync.Map
	// The loopback fixture models a private object store. Production uses a
	// public HTTPS S3 endpoint; this test uses local HTTP for an isolated trust root.
	referenceServer := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.Method {
		case http.MethodPut:
			if !strings.HasPrefix(r.Header.Get("Authorization"), "AWS4-HMAC-SHA256 ") {
				w.WriteHeader(http.StatusForbidden)
				return
			}
			data, err := io.ReadAll(r.Body)
			if err != nil {
				http.Error(w, "read", 500)
				return
			}
			objects.Store(r.URL.Path, data)
		case http.MethodGet:
			data, ok := objects.Load(r.URL.Path)
			if !ok || r.URL.Query().Get("X-Amz-Signature") == "" || r.URL.Query().Get("X-Amz-Expires") != "3600" {
				w.WriteHeader(http.StatusForbidden)
				return
			}
			w.Header().Set("Content-Type", "image/png")
			_, _ = w.Write(data.([]byte))
		default:
			w.WriteHeader(http.StatusMethodNotAllowed)
		}
	}))
	t.Cleanup(referenceServer.Close)
	if _, err := referencestorage.Save(svc.DataDir(), referencestorage.Config{
		Enabled: true, Endpoint: referenceServer.URL, Region: "fixture-region", Bucket: "fixture-bucket",
		AccessKeyID: "fixture-access", SecretAccessKey: "fixture-secret",
	}); err != nil {
		t.Fatal(err)
	}
	var expectedImages [][]byte
	var links []map[string]string
	for index, col := range []color.RGBA{{R: 235, A: 255}, {B: 220, A: 255}} {
		img := image.NewPaletted(image.Rect(0, 0, 768, 768), color.Palette{col})
		var raw bytes.Buffer
		if err := png.Encode(&raw, img); err != nil {
			t.Fatal(err)
		}
		expectedImages = append(expectedImages, bytes.Clone(raw.Bytes()))
		id := fmt.Sprintf("ref-%d", index+1)
		res, err := svc.ResourceService().UploadLocalFile(group.ID, id+".png", int64(raw.Len()), "image", 768, 768, 0, bytes.NewReader(raw.Bytes()))
		if err != nil {
			t.Fatal(err)
		}
		asset, _ := json.Marshal(map[string]any{"id": id, "kind": "image", "title": id, "coverUrl": "", "tags": []string{}, "data": map[string]any{"storageKey": "resource:" + res.ID, "mimeType": "image/png", "width": 768, "height": 768, "bytes": raw.Len()}})
		if _, err := workspace.CreateAsset(token, asset); err != nil {
			t.Fatal(err)
		}
		nodes = append(nodes, map[string]any{"id": id, "type": "image", "metadata": map[string]string{"status": "success", "assetId": id, "storageKey": "resource:" + res.ID}})
		links = append(links, map[string]string{"id": "edge-" + id, "fromNodeId": id, "toNodeId": "video"})
	}
	var creates atomic.Int32
	var upstream *httptest.Server
	upstream = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case r.Method == http.MethodPost && r.URL.Path == "/v1/videos":
			if r.Header.Get("Content-Type") != "application/json" || r.Header.Get("Authorization") != "Bearer fixture-only" {
				t.Error("invalid upstream headers")
			}
			var body struct {
				Model    string         `json:"model"`
				Prompt   string         `json:"prompt"`
				Seconds  string         `json:"seconds"`
				Images   []string       `json:"images"`
				Metadata map[string]any `json:"metadata"`
			}
			dec := json.NewDecoder(r.Body)
			dec.DisallowUnknownFields()
			if err := dec.Decode(&body); err != nil || body.Seconds != "4" || body.Prompt != "组合两张图片" || len(body.Images) != len(expectedImages) || !reflect.DeepEqual(body.Metadata, map[string]any{"ratio": "16:9", "resolution": "720p", "generate_audio": false}) {
				t.Errorf("wrong payload for model=%s duration=%q images=%d metadata=%v err=%v", body.Model, body.Seconds, len(body.Images), body.Metadata, err)
				http.Error(w, "invalid test request", http.StatusBadRequest)
				return
			}
			for i, address := range body.Images {
				if !strings.HasPrefix(address, referenceServer.URL+"/fixture-bucket/beeftv/references/") {
					t.Error("expected signed image from the reference store")
					http.Error(w, "invalid reference", 400)
					return
				}
				response, err := referenceServer.Client().Get(address)
				if err != nil {
					t.Error("cannot fetch submitted reference")
					http.Error(w, "unreachable", 400)
					return
				}
				got, readErr := io.ReadAll(response.Body)
				response.Body.Close()
				if readErr != nil || response.StatusCode != 200 || !bytes.Equal(got, expectedImages[i]) {
					t.Errorf("image %d mismatch, status=%d", i+1, response.StatusCode)
					http.Error(w, "wrong reference", 400)
					return
				}
				u, _ := url.Parse(address)
				u.RawQuery = ""
				probe, err := referenceServer.Client().Get(u.String())
				if err != nil {
					t.Error("unsigned reference check failed")
					http.Error(w, "verification failed", 500)
					return
				}
				probe.Body.Close()
				if probe.StatusCode != http.StatusForbidden {
					t.Error("unsigned reference could be read")
				}
			}
			creates.Add(1)
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"id": "job-" + body.Model, "status": "completed", "video_url": upstream.URL + "/result.mp4"})
		case r.Method == http.MethodGet && r.URL.Path == "/result.mp4":
			w.Header().Set("Content-Type", "video/mp4")
			_, _ = w.Write(movie)
		case r.Method == http.MethodGet:
			w.Header().Set("Content-Type", "application/json")
			_ = json.NewEncoder(w).Encode(map[string]any{"status": "completed", "video_url": upstream.URL + "/result.mp4"})
		default:
			http.NotFound(w, r)
		}
	}))
	t.Cleanup(upstream.Close)
	names := []string{"seedance-2.0-gz", "seedance-2.5-gz"}
	var profiles []map[string]string
	var rates []points.Rate
	for _, name := range names {
		profiles = append(profiles, map[string]string{"model": name, "capability": "video", "protocol": string(model.ChannelInterfaceNewAPIVideoReferences)})
		rates = append(rates, points.Rate{ModelKey: "channel::" + name, Resolution: "720p", PointsPerSecond: 27, APICostMicros: 200000, AllowImageReferences: true})
	}
	cfg, _ := json.Marshal(map[string]any{"videoModel": "channel::" + names[0], "channels": []any{map[string]any{"id": "channel", "enabled": true, "baseUrl": upstream.URL + "/v1", "apiKey": "fixture-only", "models": names, "modelProfiles": profiles}}})
	if err := svc.SaveLocalModelConfig(cfg); err != nil {
		t.Fatal(err)
	}
	if _, err := points.New(db).Save(0, rates, "owner"); err != nil {
		t.Fatal(err)
	}
	if _, _, err := teams.GrantPoints(group.ID, owner, "fund", 500, ""); err != nil {
		t.Fatal(err)
	}
	gen := NewGeneration(db, svc, svc.TaskService())
	svc.StartWorker()
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = svc.StopWorker(ctx)
	})
	for _, name := range names {
		t.Run(name, func(t *testing.T) {
			node := map[string]any{"id": "video", "type": "video", "metadata": map[string]any{"model": "channel::" + name, "prompt": "组合两张图片", "size": "16:9", "seconds": "4", "vquality": "720p", "generateAudio": false}}
			canvas := "test-" + name
			document, _ := json.Marshal(map[string]any{"id": canvas, "revision": 0, "title": "双参考", "nodes": append(nodes, node), "connections": links})
			if _, err := workspace.CreateCanvas(token, document); err != nil {
				t.Fatal(err)
			}
			quote, err := gen.Quote(token, canvas, "video")
			if err != nil || quote.Pricing.Points != 108 || quote.Pricing.ReferenceImages != 2 {
				t.Fatalf("quote points=%d images=%d err=%v", quote.Pricing.Points, quote.Pricing.ReferenceImages, err)
			}
			request := GenerationRequest{OperationID: "test-" + name, CanvasID: canvas, NodeID: "video", CanvasRevision: quote.CanvasRevision, ConfigRevision: quote.ConfigRevision, RateRevision: quote.Pricing.RateRevision}
			charge, _, err := gen.Submit(token, request)
			if err != nil {
				t.Fatal(err)
			}
			replay, existing, err := gen.Submit(token, request)
			if err != nil || !existing || replay.ID != charge.ID {
				t.Fatalf("unexpected replay %v %v", existing, err)
			}
			deadline := time.Now().Add(40 * time.Second)
			for {
				v, err := gen.Status(token, charge.ID)
				if err != nil {
					t.Fatal(err)
				}
				if v.Task == model.TaskStatusSucceeded && v.Charge.Status == "settled" {
					break
				}
				if v.Task == model.TaskStatusFailed || time.Now().After(deadline) {
					t.Fatalf("task %s charge %s error %s", v.Task, v.Charge.Status, v.Error)
				}
				time.Sleep(100 * time.Millisecond)
			}
		})
	}
	view, err := teams.PointAccount(group.ID, Principal{MemberID: member.ID})
	if err != nil || view.Account.Balance != 284 || creates.Load() != 2 {
		t.Fatalf("balance=%d creates=%d err=%v", view.Account.Balance, creates.Load(), err)
	}
}

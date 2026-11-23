package generation

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
	"io"
	"net/http"
	"net/http/httptest"
	"sync/atomic"
	"testing"

	"infinite-canvas/backend/internal/beeftv"
	"infinite-canvas/backend/internal/mediatools"
	"infinite-canvas/backend/internal/model"
)

type characterUploadFixturePort struct {
	allowed bool
	checks  int
}

func TestTeamCharacterUploadTranscodesFrozenImage(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	if _, err := mediatools.ResolveFFmpeg(); err != nil {
		t.Skip("FFmpeg is unavailable")
	}
	picture := image.NewRGBA(image.Rect(0, 0, 1, 1))
	picture.Set(0, 0, color.RGBA{R: 170, A: 255})
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, picture); err != nil {
		t.Fatal(err)
	}
	icon := make([]byte, 22)
	copy(icon[:6], []byte{0, 0, 1, 0, 1, 0})
	icon[6], icon[7] = 1, 1
	binary.LittleEndian.PutUint16(icon[10:12], 1)
	binary.LittleEndian.PutUint16(icon[12:14], 32)
	binary.LittleEndian.PutUint32(icon[14:18], uint32(encoded.Len()))
	binary.LittleEndian.PutUint32(icon[18:22], 22)
	icon = append(icon, encoded.Bytes()...)
	digest := sha256.Sum256(icon)
	reference := model.TeamMediaCharacterReference{TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: "character-image", Kind: "image", StorageKey: "resource:icon"}, SHA256: hex.EncodeToString(digest[:]), Bytes: int64(len(icon)), MIME: "image/x-icon"}
	input := Input{TeamCharacterContext: &model.TeamMediaCharacterContext{References: []model.TeamMediaCharacterReference{reference}}}
	ref := beeftv.LocalMediaReference{MediaReference: beeftv.MediaReference{Kind: "image", Role: "reference"}, StorageKey: reference.StorageKey, MIME: reference.MIME}
	var ticket beeftv.UploadRequest
	var uploaded []byte
	var server *httptest.Server
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/v1/media/uploads":
			if err := json.NewDecoder(r.Body).Decode(&ticket); err != nil {
				t.Error(err)
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "fixture", UploadURL: server.URL + "/put", UploadMethod: "PUT"})
		case "/put":
			uploaded, _ = io.ReadAll(r.Body)
		case "/v1/media/uploads/complete":
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{Kind: "image", URL: server.URL + "/finalized", Mime: ticket.Mime, Bytes: ticket.Bytes, SHA256: ticket.SHA256})
		default:
			t.Errorf("unexpected synthetic request %s", r.URL.Path)
		}
	}))
	defer server.Close()
	port := &characterUploadFixturePort{allowed: true}
	ctx := WithRuntime(context.Background(), Runtime{ManagedMedia: port})
	client := &beeftv.MediaClient{BaseURL: server.URL, AllowHTTPTest: true, Open: func(context.Context, string) (io.ReadCloser, string, int64, error) {
		return io.NopCloser(bytes.NewReader(icon)), reference.MIME, int64(len(icon)), nil
	}}
	if err := protectTeamCharacterUploads(ctx, client, input, []beeftv.LocalMediaReference{ref}); err != nil {
		t.Fatal(err)
	}
	if _, err := client.UploadReference(beeftv.WithUploadTarget(ctx, "image", 1), ref); err != nil {
		t.Fatal(err)
	}
	actual := sha256.Sum256(uploaded)
	if ticket.Mime != "image/png" || ticket.Bytes != int64(len(uploaded)) || ticket.SHA256 != hex.EncodeToString(actual[:]) || bytes.Equal(uploaded, icon) {
		t.Fatalf("transcoded upload did not bind the actual PNG: mime=%q bytes=%d", ticket.Mime, ticket.Bytes)
	}
	if _, err := png.Decode(bytes.NewReader(uploaded)); err != nil {
		t.Fatalf("transcoded upload is not PNG: %v", err)
	}
}

func (*characterUploadFixturePort) Sent(context.Context) (bool, error) { return false, nil }
func (*characterUploadFixturePort) Begin(*http.Request) (bool, error)  { return false, nil }
func (p *characterUploadFixturePort) ValidateTeamMediaCharacterUpload(context.Context, *model.TeamMediaCharacterContext) error {
	p.checks++
	if !p.allowed {
		return errors.New("synthetic authorization revoked")
	}
	return nil
}

func TestTeamCharacterUploadFreezesBytesAndChecksAuthorization(t *testing.T) {
	t.Setenv("CANVAS_ALLOW_PRIVATE_UPSTREAMS", "true")
	picture := image.NewRGBA(image.Rect(0, 0, 1, 1))
	picture.Set(0, 0, color.RGBA{R: 170, A: 255})
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, picture); err != nil {
		t.Fatal(err)
	}
	data := encoded.Bytes()
	sum := sha256.Sum256(data)
	reference := model.TeamMediaCharacterReference{TeamVideoFirstFrameReference: model.TeamVideoFirstFrameReference{NodeID: "character-image", Kind: "image", StorageKey: "resource:portrait"}, SHA256: hex.EncodeToString(sum[:]), Bytes: int64(len(data)), MIME: "image/png"}
	input := Input{TeamCharacterContext: &model.TeamMediaCharacterContext{References: []model.TeamMediaCharacterReference{reference}}}
	ref := beeftv.LocalMediaReference{MediaReference: beeftv.MediaReference{Kind: "image", Role: "reference"}, StorageKey: reference.StorageKey, MIME: reference.MIME}
	var tickets, uploads atomic.Int32
	var server *httptest.Server
	server = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.URL.Path {
		case "/v1/media/uploads":
			tickets.Add(1)
			var request beeftv.UploadRequest
			if json.NewDecoder(r.Body).Decode(&request) != nil || request.SHA256 != reference.SHA256 || request.Bytes != reference.Bytes || request.Mime != reference.MIME {
				t.Error("upload ticket did not use frozen content")
			}
			_ = json.NewEncoder(w).Encode(beeftv.UploadSession{Ticket: "fixture", UploadURL: server.URL + "/put", UploadMethod: "PUT"})
		case "/put":
			uploads.Add(1)
			actual, _ := io.ReadAll(r.Body)
			if !bytes.Equal(actual, data) {
				t.Error("uploaded bytes differ from the frozen reference")
			}
		case "/v1/media/uploads/complete":
			_ = json.NewEncoder(w).Encode(beeftv.UploadedMedia{Kind: "image", URL: server.URL + "/finalized", Mime: reference.MIME, Bytes: reference.Bytes, SHA256: reference.SHA256})
		default:
			t.Errorf("unexpected synthetic request %s", r.URL.Path)
		}
	}))
	defer server.Close()

	for _, scenario := range []string{"allowed", "revoked", "changed", "wrong-mime", "wrong-slot", "frame-role"} {
		t.Run(scenario, func(t *testing.T) {
			beforeTickets, beforeUploads := tickets.Load(), uploads.Load()
			port := &characterUploadFixturePort{allowed: true}
			ctx := WithRuntime(context.Background(), Runtime{ManagedMedia: port})
			local := append([]byte(nil), data...)
			contentType := "image/png"
			localRef := ref
			if scenario == "changed" {
				local[len(local)-1] ^= 1
			}
			if scenario == "wrong-mime" {
				contentType = "image/jpeg"
			}
			if scenario == "frame-role" {
				localRef.Role = "first_frame"
			}
			client := &beeftv.MediaClient{BaseURL: server.URL, AllowHTTPTest: true, Open: func(context.Context, string) (io.ReadCloser, string, int64, error) {
				return io.NopCloser(bytes.NewReader(local)), contentType, int64(len(local)), nil
			}}
			err := protectTeamCharacterUploads(ctx, client, input, []beeftv.LocalMediaReference{localRef})
			if scenario == "frame-role" {
				if err == nil {
					t.Fatal("unproved frame role was accepted")
				}
				return
			}
			if err != nil {
				t.Fatal(err)
			}
			if scenario == "revoked" {
				port.allowed = false
			}
			index := 1
			if scenario == "wrong-slot" {
				index = 2
			}
			_, err = client.UploadReference(beeftv.WithUploadTarget(ctx, "image", index), localRef)
			if scenario == "allowed" {
				if err != nil || tickets.Load() != beforeTickets+1 || uploads.Load() != beforeUploads+1 || port.checks < 3 {
					t.Fatalf("valid upload failed: err=%v checks=%d tickets=%d uploads=%d", err, port.checks, tickets.Load(), uploads.Load())
				}
			} else if err == nil || tickets.Load() != beforeTickets || uploads.Load() != beforeUploads {
				t.Fatalf("unsafe upload reached upstream: err=%v tickets=%d uploads=%d", err, tickets.Load(), uploads.Load())
			}
		})
	}
	if err := protectTeamCharacterUploads(context.Background(), &beeftv.MediaClient{}, input, []beeftv.LocalMediaReference{ref}); err == nil {
		t.Fatal("missing validator accepted a character upload")
	}
	if err := protectTeamCharacterUploads(context.Background(), &beeftv.MediaClient{}, Input{}, nil); err != nil {
		t.Fatalf("personal upload unexpectedly gated: %v", err)
	}
}

package mediaattempt

import (
	"bytes"
	"context"
	"crypto/tls"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"golang.org/x/net/http2"
	"golang.org/x/net/http2/hpack"
	"infinite-canvas/backend/internal/generation"
)

func TestTeamSingleSendBodyPreventsHTTP2TransportReplay(t *testing.T) {
	for _, protected := range []bool{false, true} {
		name := "unprotected"
		if protected {
			name = "team-single-send"
		}
		t.Run(name, func(t *testing.T) {
			certificateServer := httptest.NewUnstartedServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
			certificateServer.EnableHTTP2 = true
			certificateServer.StartTLS()
			t.Cleanup(certificateServer.Close)
			client := certificateServer.Client()
			raw, err := net.Listen("tcp", "127.0.0.1:0")
			if err != nil {
				t.Fatal(err)
			}
			listener := tls.NewListener(raw, &tls.Config{Certificates: certificateServer.TLS.Certificates, NextProtos: []string{"h2"}, MinVersion: tls.VersionTLS12})
			var streams atomic.Int32
			var wg sync.WaitGroup
			wg.Add(1)
			go func() {
				defer wg.Done()
				for {
					conn, err := listener.Accept()
					if err != nil {
						return
					}
					wg.Add(1)
					go func() {
						defer wg.Done()
						defer conn.Close()
						_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
						preface := make([]byte, len(http2.ClientPreface))
						if _, err := io.ReadFull(conn, preface); err != nil || string(preface) != http2.ClientPreface {
							return
						}
						framer := http2.NewFramer(conn, conn)
						if framer.WriteSettings() != nil {
							return
						}
						for {
							frame, err := framer.ReadFrame()
							if err != nil {
								return
							}
							switch frame := frame.(type) {
							case *http2.SettingsFrame:
								if !frame.IsAck() && framer.WriteSettingsAck() != nil {
									return
								}
							case *http2.HeadersFrame:
								if streams.Add(1) == 1 {
									if framer.WriteRSTStream(frame.StreamID, http2.ErrCodeRefusedStream) != nil {
										return
									}
									continue
								}
								var headers bytes.Buffer
								if hpack.NewEncoder(&headers).WriteField(hpack.HeaderField{Name: ":status", Value: "200"}) != nil {
									return
								}
								_ = framer.WriteHeaders(http2.HeadersFrameParam{StreamID: frame.StreamID, BlockFragment: headers.Bytes(), EndHeaders: true, EndStream: true})
								return
							}
						}
					}()
				}
			}()
			t.Cleanup(func() {
				client.CloseIdleConnections()
				_ = listener.Close()
				wg.Wait()
			})
			ctx, cancel := context.WithTimeout(context.Background(), 4*time.Second)
			defer cancel()
			body := []byte(`{"model":"fixture","prompt":"fixture"}`)
			req, err := http.NewRequestWithContext(ctx, http.MethodPost, "https://"+listener.Addr().String()+"/v1/images/generations", bytes.NewReader(body))
			if err != nil {
				t.Fatal(err)
			}
			req.Header.Set("Idempotency-Key", "channel-fixture")
			if protected {
				generation.PrepareSingleSendBody(req, body)
			}
			response, err := client.Do(req)
			if response != nil {
				defer response.Body.Close()
			}
			if protected {
				if err == nil || streams.Load() != 1 {
					t.Fatalf("protected HTTP/2 request: streams=%d err=%v", streams.Load(), err)
				}
				return
			}
			if err != nil || response == nil || response.ProtoMajor != 2 || response.StatusCode != http.StatusOK || streams.Load() != 2 {
				t.Fatalf("unprotected HTTP/2 control: streams=%d response=%v err=%v", streams.Load(), response, err)
			}
		})
	}
}

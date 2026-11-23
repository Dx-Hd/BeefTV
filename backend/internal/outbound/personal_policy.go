package outbound

import (
	"context"
	"net"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"
)

type personalEgressKey struct{}

var personalWorkspacePolicies sync.Map

func RestrictPersonalWorkspace(workspaceID string) func() {
	personalWorkspacePolicies.Store(workspaceID, struct{}{})
	return func() { personalWorkspacePolicies.Delete(workspaceID) }
}

func WithPersonalEgress(ctx context.Context) context.Context {
	return context.WithValue(ctx, personalEgressKey{}, true)
}

func WithWorkspaceEgress(ctx context.Context, workspaceID string) context.Context {
	if _, restricted := personalWorkspacePolicies.Load(workspaceID); restricted {
		return WithPersonalEgress(ctx)
	}
	return ctx
}

func IsPersonalEgress(ctx context.Context) bool {
	restricted, _ := ctx.Value(personalEgressKey{}).(bool)
	return restricted
}

func resolvePersonalHost(ctx context.Context, host string) ([]net.IP, error) {
	addresses, err := resolveOutboundHostWithPolicy(ctx, normalizeOutboundHost(host), false)
	if err != nil {
		return nil, err
	}
	for _, ip := range addresses {
		if blockedCustomRelayIP(ip) {
			return nil, BadAuthRequest("个人工作区仅允许连接公网服务")
		}
	}
	return addresses, nil
}

func validatePersonalURL(ctx context.Context, raw string) (*url.URL, error) {
	parsed, err := url.Parse(strings.TrimSpace(raw))
	if err != nil || parsed.Scheme != "https" || parsed.Hostname() == "" || parsed.User != nil || parsed.Fragment != "" {
		return nil, BadAuthRequest("个人工作区仅允许连接公网 HTTPS 服务")
	}
	if _, err := resolvePersonalHost(ctx, parsed.Hostname()); err != nil {
		return nil, err
	}
	return parsed, nil
}

var personalTransport = func() *http.Transport {
	transport := newOutboundTransport(resolvePersonalHost)
	transport.Proxy = nil
	dialer := &net.Dialer{Timeout: 15 * time.Second, KeepAlive: 30 * time.Second}
	transport.DialContext = func(ctx context.Context, network, address string) (net.Conn, error) {
		host, port, err := net.SplitHostPort(address)
		if err != nil {
			return nil, err
		}
		addresses, err := resolvePersonalHost(ctx, host)
		if err != nil {
			return nil, err
		}
		return dialValidatedAddresses(ctx, network, port, addresses, dialer.DialContext)
	}
	return transport
}()

type personalRelayTransport struct{}

func (personalRelayTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	if !IsPersonalEgress(req.Context()) {
		return customRelayTransport.RoundTrip(req)
	}
	if _, err := validatePersonalURL(req.Context(), req.URL.String()); err != nil {
		return nil, err
	}
	return personalTransport.RoundTrip(req)
}

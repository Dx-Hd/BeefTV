package outbound

import (
	"context"
	"net"
	"os"
	"strings"
	"time"
)

// A service operator may choose a public resolver for one exact storage
// hostname when the cloud's split DNS returns a link-local gateway.
func lookupOutboundAddresses(ctx context.Context, host string) ([]net.IP, error) {
	origin, server, configured := strings.Cut(os.Getenv("CANVAS_PUBLIC_DNS_ROUTE"), "=")
	if !configured || normalizeOutboundHost(origin) != host {
		return net.DefaultResolver.LookupIP(ctx, "ip", host)
	}
	ip := net.ParseIP(strings.TrimSpace(server))
	if net.ParseIP(host) != nil || ip == nil || !ip.IsGlobalUnicast() || blockedCustomRelayIP(ip) {
		return nil, BadAuthRequest("对象存储公网 DNS 配置无效")
	}
	target := net.JoinHostPort(ip.String(), "53")
	dialer := &net.Dialer{Timeout: 4 * time.Second}
	resolver := net.Resolver{PreferGo: true, Dial: func(ctx context.Context, network, _ string) (net.Conn, error) {
		return dialer.DialContext(ctx, network, target)
	}}
	addresses, err := resolver.LookupIP(ctx, "ip", host)
	if err != nil {
		return nil, err
	}
	for _, address := range addresses {
		if !address.IsGlobalUnicast() || blockedCustomRelayIP(address) {
			return nil, BadAuthRequest("对象存储域名需要公网地址")
		}
	}
	return addresses, nil
}

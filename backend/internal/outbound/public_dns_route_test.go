package outbound

import (
	"context"
	"testing"
)

func TestPublicDNSRouteIsExactAndRejectsPrivateResolvers(t *testing.T) {
	t.Setenv("CANVAS_PUBLIC_DNS_ROUTE", " bucket.example. =169.254.0.1")
	_, err := lookupOutboundAddresses(context.Background(), "bucket.example")
	if err == nil {
		t.Fatal("invalid public resolver accepted")
	}
	addrs, err := lookupOutboundAddresses(context.Background(), "127.0.0.1")
	if err != nil || len(addrs) == 0 || !addrs[0].IsLoopback() {
		t.Fatal("other names must keep normal resolution")
	}
}

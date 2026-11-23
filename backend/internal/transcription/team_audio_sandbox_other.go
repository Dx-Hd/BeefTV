//go:build !windows && !linux

package transcription

import (
	"context"
	"io"
)

func runTeamCloudDecoder(context.Context, string, []string, io.Reader, io.Writer, string) error {
	return ErrTeamCloudSandboxUnavailable
}

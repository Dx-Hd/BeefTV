package transcription

import (
	"context"
	"io"
	"os"
	"os/exec"
)

func runTeamCloudDecoder(ctx context.Context, binary string, args []string, input io.Reader, output io.Writer, tempDir string) error {
	limiter := ""
	for _, path := range []string{"/usr/bin/prlimit", "/bin/prlimit"} {
		if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() {
			limiter = path
			break
		}
	}
	if limiter == "" {
		return ErrTeamCloudSandboxUnavailable
	}
	limitedArgs := append([]string{"--as=805306368", "--cpu=60", "--fsize=269484032", "--nofile=32", "--core=0", "--", binary}, args...)
	cmd := exec.CommandContext(ctx, limiter, limitedArgs...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = input, output, io.Discard
	cmd.Env = []string{"TEMP=" + tempDir, "TMP=" + tempDir, "TMPDIR=" + tempDir}
	return cmd.Run()
}

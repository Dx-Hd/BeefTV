package mediainspect

import (
	"context"
	"errors"
	"io"
	"os"
	"os/exec"
)

func runCanvasImportVideoTool(ctx context.Context, binary string, args []string, input io.Reader, output io.Writer, tempDir string) error {
	limiter := ""
	for _, candidate := range []string{"/usr/bin/prlimit", "/bin/prlimit"} {
		if info, err := os.Stat(candidate); err == nil && info.Mode().IsRegular() {
			limiter = candidate
			break
		}
	}
	if limiter == "" {
		return errors.New("受限媒体进程不可用")
	}
	limited := append([]string{"--as=805306368", "--cpu=60", "--fsize=269484032", "--nofile=32", "--core=0", "--", binary}, args...)
	cmd := exec.CommandContext(ctx, limiter, limited...)
	cmd.Stdin, cmd.Stdout, cmd.Stderr = input, output, io.Discard
	cmd.Env = []string{"TEMP=" + tempDir, "TMP=" + tempDir, "TMPDIR=" + tempDir}
	return cmd.Run()
}

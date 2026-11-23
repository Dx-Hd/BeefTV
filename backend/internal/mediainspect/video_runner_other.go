//go:build !windows && !linux

package mediainspect

import (
	"context"
	"errors"
	"io"
)

func runCanvasImportVideoTool(context.Context, string, []string, io.Reader, io.Writer, string) error {
	return errors.New("当前平台的受限媒体进程不可用")
}

//go:build !windows

package asset

import (
	"errors"
	"fmt"
	"os"

	"golang.org/x/sys/unix"
)

func canvasImportFileIdentity(file *os.File) (string, uint64, error) {
	var info unix.Stat_t
	if err := unix.Fstat(int(file.Fd()), &info); err != nil {
		return "", 0, err
	}
	if info.Dev == 0 || info.Ino == 0 {
		return "", 0, errors.New("无法确认文件唯一身份")
	}
	return fmt.Sprintf("unix:%x:%x", info.Dev, info.Ino), uint64(info.Nlink), nil
}

//go:build windows

package localcrypto

import (
	"os"

	"golang.org/x/sys/windows"
)

// MoveFile without replacement atomically publishes on the same volume.
func publishKey(tempPath, path string) error {
	from, err := windows.UTF16PtrFromString(tempPath)
	if err != nil {
		return err
	}
	to, err := windows.UTF16PtrFromString(path)
	if err != nil {
		return err
	}
	if err = windows.MoveFile(from, to); err != nil {
		return &os.LinkError{Op: "publish workspace key", Old: tempPath, New: path, Err: err}
	}
	return nil
}

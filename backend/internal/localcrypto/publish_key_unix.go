//go:build !windows

package localcrypto

import "os"

// A hard link publishes a complete file without replacing an existing key.
func publishKey(tempPath, path string) error {
	if err := os.Link(tempPath, path); err != nil {
		return err
	}
	_ = os.Remove(tempPath)
	return nil
}

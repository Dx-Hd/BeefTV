//go:build !windows

package localcrypto

import "os"

func loosenTestKeyPermissions(path string) error { return os.Chmod(path, 0644) }

//go:build unix

package store

import (
	"os"
	"syscall"
)

func openRegularFileNoFollow(path string) (*os.File, error) {
	return os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW, 0)
}

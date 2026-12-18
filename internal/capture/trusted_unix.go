//go:build unix

package capture

import (
	"os"
	"syscall"
)

func isTrustedOwner(info os.FileInfo) bool {
	st, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return false
	}
	myUID := uint32(os.Geteuid())
	return st.Uid == 0 || st.Uid == myUID
}

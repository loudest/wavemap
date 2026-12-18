//go:build !unix

package capture

import (
	"os"
	"os/exec"
)

func isTrustedOwner(_ os.FileInfo) bool {
	return true
}

func configureSubprocess(_ *exec.Cmd) {}

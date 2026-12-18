//go:build !unix

package capture

import "os"

func isTrustedOwner(_ os.FileInfo) bool {
	return true
}

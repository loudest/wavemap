//go:build unix

package store

import (
	"path/filepath"
	"syscall"
	"testing"
)

func TestStoreRejectsFIFOWithoutBlocking(t *testing.T) {
	dir := t.TempDir()
	st, err := NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore failed: %v", err)
	}
	fifoPath := filepath.Join(dir, "recordings", "hang-trap.jsonl")
	if err := syscall.Mkfifo(fifoPath, 0o600); err != nil {
		t.Fatalf("Mkfifo failed: %v", err)
	}
	if _, err := st.LoadRecording("hang-trap.jsonl"); err == nil {
		t.Fatalf("LoadRecording must reject FIFO immediately without blocking")
	}
}

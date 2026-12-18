package store

import (
	"os"
	"path/filepath"
	"runtime"
	"testing"
)

func TestStoreAtomicPermissionsAndSymlinkProtection(t *testing.T) {
	dir := t.TempDir()
	st, err := NewStore(dir)
	if err != nil {
		t.Fatalf("NewStore failed: %v", err)
	}

	fp := PresetFloorplan("room")
	if err := st.SaveFloorplan(fp); err != nil {
		t.Fatalf("SaveFloorplan failed: %v", err)
	}
	loaded, err := st.LoadFloorplan()
	if err != nil {
		t.Fatalf("LoadFloorplan failed: %v", err)
	}
	if loaded.Name != fp.Name {
		t.Fatalf("expected floorplan name %q, got %q", fp.Name, loaded.Name)
	}

	// Same-second recordings must create distinct exclusive files without overwriting.
	r1, err := st.StartRecording("audit")
	if err != nil {
		t.Fatalf("StartRecording 1 failed: %v", err)
	}
	st.StopRecording()
	r2, err := st.StartRecording("audit")
	if err != nil {
		t.Fatalf("StartRecording 2 failed: %v", err)
	}
	st.StopRecording()
	if r1 == r2 {
		t.Fatalf("same-second recordings must not overwrite each other: both named %q", r1)
	}

	if runtime.GOOS != "windows" {
		fpPath := filepath.Join(dir, "floorplan.json")
		info, err := os.Stat(fpPath)
		if err != nil {
			t.Fatalf("stat floorplan.json: %v", err)
		}
		if info.Mode().Perm() != 0o600 {
			t.Fatalf("expected floorplan.json mode 0600, got %#o", info.Mode().Perm())
		}

		// Symlink at floorplan.json must be rejected by LoadFloorplan.
		decoy := filepath.Join(dir, "decoy.json")
		if err := os.WriteFile(decoy, []byte("{}"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.Remove(fpPath); err != nil {
			t.Fatal(err)
		}
		if err := os.Symlink(decoy, fpPath); err != nil {
			t.Fatal(err)
		}
		if _, err := st.LoadFloorplan(); err == nil {
			t.Fatalf("LoadFloorplan must reject symlinks")
		}
	}
}

package store

import (
	"os"
	"path/filepath"
	"runtime"
	"strings"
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

		// Symlink inside recordings/ must be omitted from ListRecordings and rejected by LoadRecording.
		recLink := filepath.Join(dir, "recordings", "evil-link.jsonl")
		if err := os.Symlink(decoy, recLink); err != nil {
			t.Fatal(err)
		}
		listed, err := st.ListRecordings()
		if err != nil {
			t.Fatalf("ListRecordings failed: %v", err)
		}
		for _, r := range listed {
			if r.Name == "evil-link.jsonl" {
				t.Fatalf("ListRecordings must omit symlinks")
			}
		}
		if _, err := st.LoadRecording("evil-link.jsonl"); err == nil {
			t.Fatalf("LoadRecording must reject symlinks")
		}
	}

	if fp.Calibration.WallInference.Mode != "edge" {
		t.Fatalf("PresetFloorplan must initialize WallInference default mode=edge, got %q", fp.Calibration.WallInference.Mode)
	}

	// Leading-dot recording filenames must be rejected.
	if _, err := st.LoadRecording(".hidden.jsonl"); err == nil {
		t.Fatalf("LoadRecording must reject leading-dot filenames")
	}

	// Oversized (>2 MiB) floorplan must be rejected before disk write.
	hugeFP := PresetFloorplan("room")
	hugeFP.Name = strings.Repeat("A", maxFloorplanBytes+1024)
	if err := st.SaveFloorplan(hugeFP); err == nil {
		t.Fatalf("SaveFloorplan must reject payloads larger than maxFloorplanBytes")
	}
}

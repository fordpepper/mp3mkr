package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"testing"
)

// The page's scripts must at least parse (skipped without node).
func TestUIScriptsParse(t *testing.T) {
	node, err := exec.LookPath("node")
	if err != nil {
		t.Skip("node not installed")
	}
	for i, m := range regexp.MustCompile(`(?s)<script>(.*?)</script>`).FindAllSubmatch(uiHTML, -1) {
		p := filepath.Join(t.TempDir(), "ui.js")
		os.WriteFile(p, m[1], 0o644)
		if out, err := exec.Command(node, "--check", p).CombinedOutput(); err != nil {
			t.Errorf("script %d: %s", i, out)
		}
	}
}

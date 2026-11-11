package main

// Moving a playlist to another folder (Settings → Files): only the songs
// mp3mkr made move; other files in the old folder stay where they are.

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// cleanRoot turns a typed folder into an absolute path and makes sure it exists.
func cleanRoot(root string) (string, error) {
	root = strings.TrimSpace(root)
	if root == "" {
		return "", errors.New("choose a folder first")
	}
	if strings.HasPrefix(root, "~") {
		if h, err := os.UserHomeDir(); err == nil {
			root = filepath.Join(h, root[1:])
		}
	}
	root, _ = filepath.Abs(root)
	if err := os.MkdirAll(root, 0o755); err != nil {
		return "", fmt.Errorf("cannot use folder: %v", err)
	}
	return root, nil
}

func apiMove(b map[string]any) (any, error) {
	id, _ := b["id"].(string)
	flat, _ := b["flat"].(bool)
	rawRoot, _ := b["root"].(string)
	mu.Lock()
	p := findPlaylist(id)
	if p == nil {
		mu.Unlock()
		return nil, errors.New("unknown playlist")
	}
	if rawRoot == "" {
		rawRoot = p.Root
	}
	if p.State != "" {
		mu.Unlock()
		return nil, errors.New("wait until it has finished")
	}
	mu.Unlock()
	root, err := cleanRoot(rawRoot)
	if err != nil {
		return nil, err
	}

	mu.Lock()
	defer mu.Unlock()
	if p.State != "" {
		return nil, errors.New("wait until it has finished")
	}
	oldDir := ""
	if p.Dir != "" {
		oldDir = filepath.Join(p.Root, p.Dir)
	}
	// the new place
	dir := ""
	switch {
	case flat:
		dir = "."
	case p.Dir != "" && p.Dir != "." && root == p.Root:
		dir = p.Dir // already in its own folder there
	case p.Name != "" && p.Name != "Loading…":
		old := *p
		p.Root, p.Dir = root, ""
		ensureDir(p, p.Name)
		dir = p.Dir
		p.Root, p.Dir = old.Root, old.Dir
	}
	newDir := ""
	if dir != "" {
		newDir = filepath.Join(root, dir)
		for _, q := range cfg.Playlists {
			if q != p && q.Dir != "" && filepath.Clean(filepath.Join(q.Root, q.Dir)) == filepath.Clean(newDir) {
				return nil, fmt.Errorf("%s already uses that folder. Pick another one or turn on Own folder", q.Name)
			}
		}
	}
	if oldDir == "" || newDir == "" || filepath.Clean(oldDir) == filepath.Clean(newDir) {
		// nothing downloaded yet (or nothing changes): just remember the choice
		p.Root, p.Dir = root, dir
		saveConfig()
		go pushState()
		return nil, nil
	}
	p.State, p.Phase, p.Progress = "moving", "Moving files", ""
	go movePlaylist(p, oldDir, root, dir)
	go pushState()
	return nil, nil
}

func movePlaylist(p *Playlist, oldDir, root, dir string) {
	newDir := filepath.Join(root, dir)
	err := moveSongs(p, oldDir, newDir)
	mu.Lock()
	p.State, p.Phase, p.Progress = "", "", ""
	if err == nil {
		p.Root, p.Dir = root, dir
	}
	saveConfig()
	mu.Unlock()
	pushState()
	if err != nil {
		logf("Could not move %s: %v", p.Name, err)
		hub.send("toast", "Could not move "+p.Name+": "+err.Error())
		return
	}
	mediaScan(newDir)
}

func moveSongs(p *Playlist, oldDir, newDir string) error {
	if err := os.MkdirAll(newDir, 0o755); err != nil {
		return err
	}
	renameMu.Lock()
	defer renameMu.Unlock()
	man := loadManifest(oldDir)
	used := map[string]bool{}
	if ents, err := os.ReadDir(newDir); err == nil {
		for _, e := range ents {
			used[strings.ToLower(e.Name())] = true
		}
	}
	n, total := 0, len(man.Tracks)
	for id, e := range man.Tracks {
		src := filepath.Join(oldDir, e.File)
		if _, err := os.Stat(src); err != nil {
			continue // gone already: the next sync gets it again
		}
		name := uniqueName(strings.TrimSuffix(e.File, ".mp3"), used)
		used[strings.ToLower(name)] = true
		if err := moveFile(src, filepath.Join(newDir, name)); err != nil {
			saveManifest(oldDir, man) // the ones moved so far are in the new folder…
			return err                // …but the playlist stays where it was; a sync fixes the rest
		}
		e.File = name
		man.Tracks[id] = e
		n++
		setState(p, func(p *Playlist) { p.Progress = fmt.Sprintf("%d of %d songs moved", n, total) })
	}
	man.Folder = newDir
	saveManifest(newDir, man)
	deleteManifest(oldDir)
	if filepath.Clean(oldDir) != filepath.Clean(p.Root) || p.Dir != "." {
		os.Remove(oldDir) // only if empty
	}
	logf("Moved %s: %d songs from %s to %s", p.Name, n, oldDir, newDir)
	return nil
}

// moveFile renames, or copies and deletes when the folders are on different drives.
func moveFile(src, dst string) error {
	if err := os.Rename(src, dst); err == nil {
		return nil
	}
	if err := copyFile(src, dst); err != nil {
		os.Remove(dst)
		return err
	}
	return os.Remove(src)
}

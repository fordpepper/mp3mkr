package main

// Pausing a sync: running downloads stop (their songs go back in the queue,
// half-downloaded files are thrown away) and nothing new starts until resume.
// Songs already downloaded are still finished.

import (
	"os"
	"os/exec"
	"path/filepath"
	"sync/atomic"
	"time"
)

var (
	runs      = map[string]*syncRun{} // playlist id -> running sync (guarded by mu)
	pausedAll atomic.Bool             // "Pause downloads": every sync, also ones waiting their turn
)

func (r *syncRun) register() {
	mu.Lock()
	runs[r.p.ID] = r
	mu.Unlock()
	if pausedAll.Load() {
		r.setPaused(true)
	}
}

func (r *syncRun) unregister() {
	mu.Lock()
	if runs[r.p.ID] == r {
		delete(runs, r.p.ID)
	}
	more := false
	for _, p := range cfg.Playlists {
		more = more || (p != r.p && p.State == "syncing")
	}
	mu.Unlock()
	if !more {
		pausedAll.Store(false) // nothing left to pause
	}
}

// waitResume blocks while the sync is paused.
func (r *syncRun) waitResume() {
	r.mu.Lock()
	for r.paused {
		ch := r.resume
		r.mu.Unlock()
		select {
		case <-ch:
		case <-quit:
			return
		}
		r.mu.Lock()
	}
	r.mu.Unlock()
}

func (r *syncRun) isPaused() bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	return r.paused
}

func (r *syncRun) setPaused(on bool) {
	r.mu.Lock()
	if on == r.paused {
		r.mu.Unlock()
		return
	}
	r.paused = on
	if on {
		r.resume = make(chan struct{})
		r.pausedAt = time.Now()
		for c := range r.procs {
			r.halted[c] = true
			killTree(c)
		}
		r.speeds, r.flow = map[string]dlStat{}, nil
	} else {
		close(r.resume)
		r.start = r.start.Add(time.Since(r.pausedAt)) // time paused does not count for the estimate
	}
	r.mu.Unlock()
	if on {
		setState(r.p, func(p *Playlist) { p.Speed, p.ETA, p.FinishAt = 0, 0, 0 })
	}
	if on {
		logf("Paused %s", r.name)
	} else {
		logf("Resumed %s", r.name)
	}
}

// trackProc remembers a running download so a pause can stop it.
func (r *syncRun) trackProc(c *exec.Cmd, add bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.procs == nil {
		r.procs, r.halted = map[*exec.Cmd]bool{}, map[*exec.Cmd]bool{}
	}
	if add {
		r.procs[c] = true
		if r.paused { // paused while starting
			r.halted[c] = true
			killTree(c)
		}
	} else {
		delete(r.procs, c)
	}
}

func (r *syncRun) wasHalted(c *exec.Cmd) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	h := r.halted[c]
	delete(r.halted, c)
	return h
}

// dropPartial removes what a stopped download left behind.
func (r *syncRun) dropPartial(ytid string) {
	m, _ := filepath.Glob(filepath.Join(r.tmp, ytid+".*"))
	for _, f := range m {
		os.Remove(f)
	}
}

// apiPause pauses or resumes all downloads.
func apiPause(b map[string]any) (any, error) {
	on, _ := b["pause"].(bool)
	if on && !busyNow() {
		on = false
	}
	pausedAll.Store(on)
	mu.Lock()
	var list []*syncRun
	for _, r := range runs {
		list = append(list, r)
	}
	mu.Unlock()
	for _, r := range list {
		r.setPaused(on)
	}
	pushState()
	return nil, nil
}

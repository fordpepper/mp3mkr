//go:build windows

package main

import (
	"os/exec"
	"strconv"
)

func ownGroup(c *exec.Cmd) {}

// killTree stops a helper and the processes it started (yt-dlp.exe unpacks
// itself and runs as a child process).
func killTree(c *exec.Cmd) {
	if c.Process == nil {
		return
	}
	k := exec.Command("taskkill", "/T", "/F", "/PID", strconv.Itoa(c.Process.Pid))
	hideWindow(k)
	if k.Run() != nil {
		c.Process.Kill()
	}
}

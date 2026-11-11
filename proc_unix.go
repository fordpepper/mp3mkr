//go:build !windows

package main

import (
	"os/exec"
	"syscall"
)

// ownGroup puts a helper in its own process group, so killTree also stops
// the processes it starts.
func ownGroup(c *exec.Cmd) {
	if c.SysProcAttr == nil {
		c.SysProcAttr = &syscall.SysProcAttr{}
	}
	c.SysProcAttr.Setpgid = true
}

func killTree(c *exec.Cmd) {
	if c.Process == nil {
		return
	}
	if syscall.Kill(-c.Process.Pid, syscall.SIGKILL) != nil {
		c.Process.Kill()
	}
}

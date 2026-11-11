//go:build lite

package main

// The lite builds have no helper programs inside. They download yt-dlp,
// ffmpeg and deno into the temp folder (RAM on many Linux systems), which
// the system empties by itself, so nothing stays on the disk.
func init() { liteMode = true }

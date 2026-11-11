//go:build server

package main

// mp3mkr-server: shares mp3mkr in the local network by default (see server.go).
func init() { serverMode = true }

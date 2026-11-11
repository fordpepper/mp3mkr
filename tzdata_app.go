//go:build android_app

package main

// The Android app passes the phone's time zone in TZ; Android has no zoneinfo
// files a Linux program can read, so build the time zone data in.
import _ "time/tzdata"

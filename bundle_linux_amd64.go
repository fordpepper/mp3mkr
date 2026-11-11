//go:build !android_app && !lite

package main

import "embed"

// The helper programs built into the Linux binary (fetched by build.sh).
//
//go:embed assets/linux_amd64/tools.tar.xz assets/linux_amd64/yt-dlp.tag
var bundled embed.FS

func init() {
	bundleFS = bundled
	bundleDir = "assets/linux_amd64"
}

//go:build !android_app && !lite

package main

import "embed"

// The helper programs built into the Linux (arm64) server binary (fetched by build.sh).
//
//go:embed assets/linux_arm64/yt-dlp.zip assets/linux_arm64/yt-dlp.tag assets/linux_arm64/ffmpeg.gz assets/linux_arm64/deno.zip
var bundled embed.FS

func init() {
	bundleFS = bundled
	bundleDir = "assets/linux_arm64"
}

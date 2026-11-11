//go:build !android_app && !lite

package main

import "embed"

// The helper programs built into the Linux binary (fetched by build.sh).
//
//go:embed assets/linux_amd64/yt-dlp.zip assets/linux_amd64/yt-dlp.tag assets/linux_amd64/ffmpeg.gz assets/linux_amd64/deno.zip
var bundled embed.FS

func init() {
	bundleFS = bundled
	bundleDir = "assets/linux_amd64"
}

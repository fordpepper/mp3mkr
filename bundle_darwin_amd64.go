//go:build !android_app && !lite

package main

import "embed"

// The helper programs built into the macOS (amd64) binary (fetched by build.sh).
//
//go:embed assets/darwin_amd64/yt-dlp.zip assets/darwin_amd64/yt-dlp.tag assets/darwin_amd64/ffmpeg.gz assets/darwin_amd64/deno.zip
var bundled embed.FS

func init() {
	bundleFS = bundled
	bundleDir = "assets/darwin_amd64"
}

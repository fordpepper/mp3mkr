#!/bin/sh
# Builds the apps into dist/. Developers only; users just run the file.
#
#   dist/mp3mkr          Linux x86-64, yt-dlp + ffmpeg + deno built in
#   dist/mp3mkr.exe      Windows x86-64, yt-dlp + ffmpeg + deno built in
#   dist/mp3mkr.apk      Android app (arm64), Python + yt-dlp + ffmpeg built in
#   dist/mp3mkr-macos-arm64, -amd64   macOS (Apple Silicon, Intel), yt-dlp + ffmpeg + deno built in
#
#   ./build.sh            build all (downloads the helper programs the first time)
#   dist/mp3mkr-lite, -lite.exe, -macos-lite.zip   the same without helper programs inside
#   dist/mp3mkr-server-x64, -arm64   Linux server for the local network (tools built in)
#
#   ./build.sh linux      build one: linux, windows, macos, android, lite or server
#   ./build.sh --refresh  fetch the newest helper programs, then build
set -e
cd "$(dirname "$0")"
REFRESH=; [ "$1" = "--refresh" ] && { REFRESH=1; shift; }
TARGETS=${*:-linux windows macos android lite server}
LD="-s -w -X main.version=${MP3MKR_VERSION:-dev}"
get() { curl -fsSL --retry 5 --retry-delay 3 --retry-all-errors --connect-timeout 20 --speed-limit 2000 --speed-time 30 -o "$@"; }

# fetch <assets dir> <yt-dlp asset> <deno triple> <os>
fetch() {
  A=$1; tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
  echo "[$4] downloading yt-dlp…"
  tag=$(curl -fsSL --retry 5 https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1)
  get "$tmp/yt-dlp.zip" "https://github.com/yt-dlp/yt-dlp/releases/download/$tag/$2"
  get "$tmp/SUMS" "https://github.com/yt-dlp/yt-dlp/releases/download/$tag/SHA2-256SUMS"
  echo "$(grep " $2\$" "$tmp/SUMS" | cut -d' ' -f1)  $tmp/yt-dlp.zip" | sha256sum -c --quiet -
  printf '%s' "$tag" > "$tmp/yt-dlp.tag"

  echo "[$4] downloading ffmpeg…"
  if [ "${4%-*}" = macos ]; then
    a=${4#macos-}
    get "$tmp/ff.zip" "https://ffmpeg.martin-riedl.de/redirect/latest/macos/$a/release/ffmpeg.zip"
    unzip -q -j "$tmp/ff.zip" ffmpeg -d "$tmp"
    gzip -9c "$tmp/ffmpeg" > "$tmp/ffmpeg.gz"
  elif [ "$4" = windows ]; then
    get "$tmp/ff.zip" https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-lgpl.zip
    unzip -q -j "$tmp/ff.zip" '*/bin/ffmpeg.exe' -d "$tmp"
    gzip -9c "$tmp/ffmpeg.exe" > "$tmp/ffmpeg.gz"
  else
    fa=amd64; fb=linux64; [ "$4" = linux-arm64 ] && { fa=arm64; fb=linuxarm64; }
    if [ -z "$FFMPEG_FALLBACK" ] && get "$tmp/ff.tar.xz" https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-$fa-static.tar.xz &&
       get "$tmp/ff.md5" https://johnvansickle.com/ffmpeg/releases/ffmpeg-release-$fa-static.tar.xz.md5 &&
       echo "$(cut -d' ' -f1 "$tmp/ff.md5")  $tmp/ff.tar.xz" | md5sum -c --quiet -; then
      tar -xJf "$tmp/ff.tar.xz" -C "$tmp" --wildcards '*/ffmpeg'
    else
      echo "  main mirror failed, using GitHub build instead"
      get "$tmp/ff.tar.xz" https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-$fb-gpl.tar.xz
      tar -xJf "$tmp/ff.tar.xz" -C "$tmp" --wildcards '*/bin/ffmpeg'
    fi
    gzip -9c "$(find "$tmp" -type f -name ffmpeg | head -1)" > "$tmp/ffmpeg.gz"
  fi

  echo "[$4] downloading deno…"
  get "$tmp/deno.zip" "https://github.com/denoland/deno/releases/latest/download/deno-$3.zip"
  get "$tmp/deno.sha" "https://github.com/denoland/deno/releases/latest/download/deno-$3.zip.sha256sum"
  echo "$(grep -oiE '[0-9a-f]{64}' "$tmp/deno.sha" | head -1 | tr A-F a-f)  $tmp/deno.zip" | sha256sum -c --quiet -

  # only replace the old files once everything downloaded and checked out
  mkdir -p "$A"
  mv "$tmp/yt-dlp.zip" "$tmp/yt-dlp.tag" "$tmp/ffmpeg.gz" "$tmp/deno.zip" "$A/"
  rm -rf "$tmp"; trap - EXIT
  pack "$A"
  echo "[$4] helper programs ready (yt-dlp $tag)"
}

# pack <assets dir>: one tools.tar.xz (yt-dlp folder, ffmpeg, deno), the smallest form
pack() {
  A=$1; x=; case $A in *windows*) x=.exe;; esac
  echo "[$A] packing the tools with xz (takes a few minutes)…"
  p=$(mktemp -d); mkdir -p "$p/yt-dlp"
  unzip -q "$A/yt-dlp.zip" -d "$p/yt-dlp" && unzip -q "$A/deno.zip" -d "$p" && gzip -dc "$A/ffmpeg.gz" > "$p/ffmpeg$x"
  chmod 755 "$p/ffmpeg$x" "$p/deno$x" "$p"/yt-dlp/yt-dlp*
  tar -C "$p" --owner=0 --group=0 -cf - . | xz -9e -T0 > "$A/tools.tar.xz.new" && mv "$A/tools.tar.xz.new" "$A/tools.tar.xz"
  rm -rf "$p"
}
# tools needed: fetch them, or only repack ones fetched before
need() {
  if [ -z "$REFRESH" ] && [ -f "$1/yt-dlp.zip" ] && [ -f "$1/ffmpeg.gz" ] && [ -f "$1/deno.zip" ]; then
    [ -f "$1/tools.tar.xz" ] || pack "$1"
    return 1
  fi
  return 0
}
mkdir -p dist
for t in $TARGETS; do
  case $t in
    linux)
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      echo "building dist/mp3mkr…"
      CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -trimpath -ldflags="-s -w -X main.version=${MP3MKR_VERSION:-dev}" -o dist/mp3mkr . ;;
    windows)
      need assets/windows_amd64 && fetch assets/windows_amd64 yt-dlp_win.zip x86_64-pc-windows-msvc windows
      echo "building dist/mp3mkr.exe…"
      CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build -trimpath -ldflags="-s -w -H windowsgui -X main.version=${MP3MKR_VERSION:-dev}" -o dist/mp3mkr.exe . ;;
    macos) # one plain program per kind of Mac: half the size of one for both
      need assets/darwin_arm64 && fetch assets/darwin_arm64 yt-dlp_macos.zip aarch64-apple-darwin macos-arm64
      need assets/darwin_amd64 && fetch assets/darwin_amd64 yt-dlp_macos.zip x86_64-apple-darwin macos-amd64
      echo "building dist/mp3mkr-macos-arm64 and -amd64…"
      for a in arm64 amd64; do
        CGO_ENABLED=0 GOOS=darwin GOARCH=$a go build -trimpath -ldflags="$LD" -o dist/mp3mkr-macos-$a .
      done ;;
    lite) # no helper programs inside: they are downloaded to the temp folder when needed
      echo "building the lite versions…"
      CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -tags lite -trimpath -ldflags="$LD" -o dist/mp3mkr-lite .
      CGO_ENABLED=0 GOOS=windows GOARCH=amd64 go build -tags lite -trimpath -ldflags="$LD -H windowsgui" -o dist/mp3mkr-lite.exe .
      M=build/macos-lite; mkdir -p $M
      for a in arm64 amd64; do
        CGO_ENABLED=0 GOOS=darwin GOARCH=$a go build -tags lite -trimpath -ldflags="$LD" -o $M/mp3mkr-$a .
      done
      go run ./tools/macapp bundle $M/mp3mkr.app $M/mp3mkr-arm64 $M/mp3mkr-amd64 "${MP3MKR_VERSION:-$(date +%Y.%m.%d)}"
      if command -v rcodesign >/dev/null; then rcodesign sign $M/mp3mkr.app >/dev/null; fi
      rm -f dist/mp3mkr-macos-lite.zip
      go run ./tools/macapp zip $M/mp3mkr.app dist/mp3mkr-macos-lite.zip ;;
    server) # Linux, shared in the local network; tools always built in
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      need assets/linux_arm64 && fetch assets/linux_arm64 yt-dlp_linux_aarch64.zip aarch64-unknown-linux-gnu linux-arm64
      echo "building the servers…"
      CGO_ENABLED=0 GOOS=linux GOARCH=amd64 go build -tags server -trimpath -ldflags="$LD" -o dist/mp3mkr-server-x64 .
      CGO_ENABLED=0 GOOS=linux GOARCH=arm64 go build -tags server -trimpath -ldflags="$LD" -o dist/mp3mkr-server-arm64 . ;;
    android)
      sh android/build-apk.sh ${REFRESH:+--refresh} ;;
    *) echo "unknown target $t (linux, windows, macos, android, lite, server)"; exit 1 ;;
  esac
done
ls -lh dist/

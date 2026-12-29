#!/bin/sh
# Builds the apps into dist/<os>/, named as they are published. Developers only.
# Needs Rust (rustup), zig and cargo-zigbuild (to build for every system from
# Linux), curl, unzip and xz; Android also the Android SDK (android/build-apk.sh).
# Only the main kind of computer of each system: x64 PCs, Apple Silicon Macs, arm64 phones.
#
#   web            the page in the browser, helper programs built in
#   web-lite       the same, nothing built in: the tools are downloaded when needed
#   terminal-lite  only the terminal, nothing built in
#
#   dist/linux/    mp3mkr-linux-web, mp3mkr-linux-web-lite.tar.gz, mp3mkr-linux-terminal-lite,
#                  mp3mkr-linux-server (shared in the local network, tools built in)
#   dist/macos/    mp3mkr-macos-web, mp3mkr-macos-web-lite.zip, mp3mkr-macos-terminal-lite
#   dist/windows/  mp3mkr-windows-web.exe, mp3mkr-windows-web-lite.exe, mp3mkr-windows-terminal-lite.exe
#   dist/android/  mp3mkr-android.apk
#
#   ./build.sh            build everything (downloads the helper programs the first time)
#   ./build.sh linux      build one system: linux, macos, windows or android
#   ./build.sh --refresh  fetch the newest helper programs, then build
set -e
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$HOME/.local/opt/zig:$PATH"
# the programs keep no paths of this computer (they show up in error messages)
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=$HOME=~"
export CFLAGS="${CFLAGS:+$CFLAGS }-ffile-prefix-map=$HOME=~"
REFRESH=; [ "$1" = "--refresh" ] && { REFRESH=1; shift; }
TARGETS=${*:-linux macos windows android}
export MP3MKR_VERSION=${MP3MKR_VERSION:-dev}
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
# build <rust target> <features> <output>: one program, with the tools of <assets dir> when given
build() {
  T=$1; F=$2; OUT=$3; A=$4
  if [ -n "$A" ]; then
    MP3MKR_TOOLS="$PWD/$A/tools.tar.xz" MP3MKR_TOOLS_TAG="$PWD/$A/yt-dlp.tag" \
      cargo zigbuild -q --release --bin mp3mkr --target "$T" --features "bundle $F"
  else
    cargo zigbuild -q --release --bin mp3mkr --target "$T" --features "$F"
  fi
  x=; case $T in *windows*) x=.exe;; esac
  cp "target/$T/release/mp3mkr$x" "$OUT"
}
macapp() { cargo run -q --release --bin macapp -- "$@"; }
mkdir -p dist build
V=$MP3MKR_VERSION; [ "$V" = dev ] && V=$(date +%Y.%m.%d)
for t in $TARGETS; do
  D=dist/$t; mkdir -p "$D"
  case $t in
    linux)
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      L=x86_64-unknown-linux-musl
      echo "building the Linux versions…"
      build $L "" $D/mp3mkr-linux-web assets/linux_amd64
      build $L lite build/mp3mkr-lite
      mkdir -p build/lite && cp build/mp3mkr-lite build/lite/mp3mkr
      tar -C build/lite -czf $D/mp3mkr-linux-web-lite.tar.gz --owner=0 --group=0 mp3mkr
      build $L "terminal lite" $D/mp3mkr-linux-terminal-lite
      build $L server $D/mp3mkr-linux-server assets/linux_amd64 ;;
    macos) # Apple Silicon
      need assets/darwin_arm64 && fetch assets/darwin_arm64 yt-dlp_macos.zip aarch64-apple-darwin macos-arm64
      M=aarch64-apple-darwin
      echo "building the macOS versions…"
      build $M "" $D/mp3mkr-macos-web assets/darwin_arm64
      build $M lite build/mp3mkr-mac
      macapp bundle build/mac/mp3mkr.app build/mp3mkr-mac "$V"
      if command -v rcodesign >/dev/null; then rcodesign sign build/mac/mp3mkr.app >/dev/null; fi
      rm -f $D/mp3mkr-macos-web-lite.zip
      macapp zip build/mac/mp3mkr.app $D/mp3mkr-macos-web-lite.zip
      build $M "terminal lite" $D/mp3mkr-macos-terminal-lite ;;
    windows)
      need assets/windows_amd64 && fetch assets/windows_amd64 yt-dlp_win.zip x86_64-pc-windows-msvc windows
      W=x86_64-pc-windows-gnu
      echo "building the Windows versions…"
      build $W "" $D/mp3mkr-windows-web.exe assets/windows_amd64
      build $W lite $D/mp3mkr-windows-web-lite.exe
      build $W "terminal lite" $D/mp3mkr-windows-terminal-lite.exe ;;
    android)
      sh android/build-apk.sh ${REFRESH:+--refresh}
      mv dist/mp3mkr.apk $D/mp3mkr-android.apk ;;
    *) echo "unknown system $t (linux, macos, windows, android)"; exit 1 ;;
  esac
done
ls -lhR dist/

#!/bin/sh
# Builds the apps into dist/, named as they are published. Developers only.
# Needs Rust (rustup), zig and cargo-zigbuild (to build for every system from
# Linux), curl, unzip and xz; Android also the Android SDK (android/build-apk.sh).
#
#   mp3mkr-linux, mp3mkr-windows.exe,                 helper programs built in
#   mp3mkr-macos-apple-silicon, mp3mkr-macos-intel
#   mp3mkr-linux-server-x64, -arm64                   Linux, shared in the local network
#   mp3mkr-linux-lite.tar.gz, mp3mkr-windows-lite.exe, nothing built in: the tools are
#   mp3mkr-macos-lite-apple-silicon.zip, -intel.zip   downloaded to the temp folder
#   mp3mkr-android.apk                                Android (arm64)
#   mp3mkr-terminal-linux-x64, -arm64, -windows.exe,  only the terminal, helper programs
#   -macos-apple-silicon, -macos-intel                built in
#
#   ./build.sh            build everything (downloads the helper programs the first time)
#   ./build.sh linux      build one: linux, windows, macos, server, lite, terminal or android
#   ./build.sh --refresh  fetch the newest helper programs, then build
set -e
cd "$(dirname "$0")"
export PATH="$HOME/.cargo/bin:$HOME/.local/opt/zig:$PATH"
REFRESH=; [ "$1" = "--refresh" ] && { REFRESH=1; shift; }
TARGETS=${*:-linux windows macos server lite terminal android}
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
mkdir -p dist
for t in $TARGETS; do
  case $t in
    linux)
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      echo "building mp3mkr-linux…"
      build x86_64-unknown-linux-musl "" dist/mp3mkr-linux assets/linux_amd64 ;;
    windows)
      need assets/windows_amd64 && fetch assets/windows_amd64 yt-dlp_win.zip x86_64-pc-windows-msvc windows
      echo "building mp3mkr-windows.exe…"
      build x86_64-pc-windows-gnu "" dist/mp3mkr-windows.exe assets/windows_amd64 ;;
    macos) # one program per kind of Mac: half the size of one for both
      need assets/darwin_arm64 && fetch assets/darwin_arm64 yt-dlp_macos.zip aarch64-apple-darwin macos-arm64
      need assets/darwin_amd64 && fetch assets/darwin_amd64 yt-dlp_macos.zip x86_64-apple-darwin macos-amd64
      echo "building mp3mkr-macos-apple-silicon and -intel…"
      build aarch64-apple-darwin "" dist/mp3mkr-macos-apple-silicon assets/darwin_arm64
      build x86_64-apple-darwin "" dist/mp3mkr-macos-intel assets/darwin_amd64 ;;
    server) # Linux, shared in the local network; tools always built in
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      need assets/linux_arm64 && fetch assets/linux_arm64 yt-dlp_linux_aarch64.zip aarch64-unknown-linux-gnu linux-arm64
      echo "building the servers…"
      build x86_64-unknown-linux-musl server dist/mp3mkr-linux-server-x64 assets/linux_amd64
      build aarch64-unknown-linux-musl server dist/mp3mkr-linux-server-arm64 assets/linux_arm64 ;;
    lite) # nothing built in: the tools are downloaded to the temp folder when needed
      echo "building the lite versions…"
      V=$MP3MKR_VERSION; [ "$V" = dev ] && V=$(date +%Y.%m.%d)
      build x86_64-unknown-linux-musl lite build/mp3mkr-lite
      mkdir -p build/lite && cp build/mp3mkr-lite build/lite/mp3mkr
      tar -C build/lite -czf dist/mp3mkr-linux-lite.tar.gz --owner=0 --group=0 mp3mkr
      build x86_64-pc-windows-gnu lite dist/mp3mkr-windows-lite.exe
      for m in "aarch64-apple-darwin apple-silicon" "x86_64-apple-darwin intel"; do
        set -- $m
        build $1 lite build/mp3mkr-mac-$2
        macapp bundle build/mac-$2/mp3mkr.app build/mp3mkr-mac-$2 "$V"
        if command -v rcodesign >/dev/null; then rcodesign sign build/mac-$2/mp3mkr.app >/dev/null; fi
        rm -f dist/mp3mkr-macos-lite-$2.zip
        macapp zip build/mac-$2/mp3mkr.app dist/mp3mkr-macos-lite-$2.zip
      done ;;
    terminal) # only the terminal, for every system; tools built in
      need assets/linux_amd64 && fetch assets/linux_amd64 yt-dlp_linux.zip x86_64-unknown-linux-gnu linux
      need assets/linux_arm64 && fetch assets/linux_arm64 yt-dlp_linux_aarch64.zip aarch64-unknown-linux-gnu linux-arm64
      need assets/windows_amd64 && fetch assets/windows_amd64 yt-dlp_win.zip x86_64-pc-windows-msvc windows
      need assets/darwin_arm64 && fetch assets/darwin_arm64 yt-dlp_macos.zip aarch64-apple-darwin macos-arm64
      need assets/darwin_amd64 && fetch assets/darwin_amd64 yt-dlp_macos.zip x86_64-apple-darwin macos-amd64
      echo "building the terminal versions…"
      build x86_64-unknown-linux-musl terminal dist/mp3mkr-terminal-linux-x64 assets/linux_amd64
      build aarch64-unknown-linux-musl terminal dist/mp3mkr-terminal-linux-arm64 assets/linux_arm64
      build x86_64-pc-windows-gnu terminal dist/mp3mkr-terminal-windows.exe assets/windows_amd64
      build aarch64-apple-darwin terminal dist/mp3mkr-terminal-macos-apple-silicon assets/darwin_arm64
      build x86_64-apple-darwin terminal dist/mp3mkr-terminal-macos-intel assets/darwin_amd64 ;;
    android)
      sh android/build-apk.sh ${REFRESH:+--refresh}
      cp dist/mp3mkr.apk dist/mp3mkr-android.apk ;;
    *) echo "unknown target $t (linux, windows, macos, server, lite, terminal, android)"; exit 1 ;;
  esac
done
ls -lh dist/

#!/bin/sh
# Builds dist/mp3mkr.apk: the Android app with everything inside (Python,
# yt-dlp, QuickJS, ffmpeg and the mp3mkr program). No Gradle needed, only
# the Android SDK build tools:
#   sdkmanager "build-tools;36.0.0" "platforms;android-35"
set -e
cd "$(dirname "$0")/.."
SDK=${ANDROID_HOME:-$HOME/Android/sdk}
BT=$SDK/build-tools/36.0.0
JAR=$SDK/platforms/android-35/android.jar
YDA=0.18.1 # youtubedl-android: Python, QuickJS and ffmpeg built for Android
A=assets/android
B=build/android
KS=${MP3MKR_KEYSTORE:-$HOME/.android/mp3mkr.keystore}
[ -x "$BT/aapt2" ] && [ -f "$JAR" ] || { echo "Android SDK build tools missing in $SDK"; exit 1; }
get() { curl -fsSL --retry 5 --retry-delay 3 --retry-all-errors -o "$@"; }

# 1. helper programs (cached in assets/android)
mkdir -p "$A"
for m in library ffmpeg; do
  [ -f "$A/$m-$YDA.aar" ] || { echo "downloading $m $YDA…"; get "$A/$m-$YDA.aar" "https://repo1.maven.org/maven2/io/github/junkfood02/youtubedl-android/$m/$YDA/$m-$YDA.aar"; }
done
if [ "$1" = "--refresh" ] || [ ! -f "$A/yt-dlp" ]; then
  tag=$(curl -fsSL https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1)
  echo "downloading yt-dlp $tag…"
  get "$A/yt-dlp.new" "https://github.com/yt-dlp/yt-dlp/releases/download/$tag/yt-dlp"
  get "$A/SUMS" "https://github.com/yt-dlp/yt-dlp/releases/download/$tag/SHA2-256SUMS"
  echo "$(grep ' yt-dlp$' "$A/SUMS" | cut -d' ' -f1)  $A/yt-dlp.new" | sha256sum -c --quiet -
  mv "$A/yt-dlp.new" "$A/yt-dlp"; printf '%s' "$tag" > "$A/yt-dlp.tag"; rm -f "$A/SUMS"
fi
tag=$(cat "$A/yt-dlp.tag")

# 2. native files: the mp3mkr program (Rust) and the helpers, all as lib*.so so Android
#    unpacks them somewhere they may run from
# MP3MKR_ABIS picks the processor types (x86_64 is for the emulator)
rm -rf "$B"; mkdir -p "$B/gen" "$B/classes" "$B/dex"
for abi in ${MP3MKR_ABIS:-arm64-v8a}; do
  L=$B/apk/lib/$abi; mkdir -p "$L"
  case $abi in arm64-v8a) RT=aarch64-linux-android ;; x86_64) RT=x86_64-linux-android ;; *) echo "unsupported ABI $abi"; exit 1 ;; esac
  echo "building the mp3mkr program for Android ($abi)…"
  # built against Android's own C library: Android's security filter for apps
  # only allows the system calls it uses (a musl build is killed on x86)
  NDK=${ANDROID_NDK:-$(ls -d "$SDK"/ndk/* 2>/dev/null | sort -V | tail -1)}
  [ -d "$NDK" ] || { echo "Android NDK missing: sdkmanager \"ndk;27.2.12479018\""; exit 1; }
  TC=$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin
  U=$(echo "$RT" | tr 'a-z-' 'A-Z_'); u=$(echo "$RT" | tr '-' '_')
  env PATH="$HOME/.cargo/bin:$PATH" MP3MKR_ANDROID_YTDLP_TAG="$tag" MP3MKR_VERSION="${MP3MKR_VERSION:-dev}" \
    "CARGO_TARGET_${U}_LINKER=$TC/${RT}26-clang" "CC_$u=$TC/${RT}26-clang" "AR_$u=$TC/llvm-ar" \
    cargo build -q --release --bin mp3mkr --target $RT
  cp "target/$RT/release/mp3mkr" "$L/libmp3mkr.so"
  for m in library ffmpeg; do unzip -q -o -j "$A/$m-$YDA.aar" "jni/$abi/*" -d "$L"; done
  # repack Python and ffmpeg with xz (a third smaller than the zips they come in)
  for m in python ffmpeg; do
    z="$(cd "$L" && pwd)/lib$m.zip.so"; [ -f "$z" ] || continue
    p=$(mktemp -d); (cd "$p" && unzip -q "$z")
    tar -C "$p" --owner=0 --group=0 -cf - . | xz -9e -T0 > "$L/lib$m.txz.so" && rm -f "$z"
    rm -rf "$p"
  done
  rm -f "$L/libffprobe.so"
  cp "$A/yt-dlp" "$L/libytdlp.so"
done

# 3. resources, code, package, sign
echo "packaging…"
VC=$(date +%y%m%d%H); VN=${MP3MKR_VERSION:-$(date +%Y.%m.%d)}
"$BT/aapt2" compile --dir android/res -o "$B/res.zip"
"$BT/aapt2" link -o "$B/base.apk" -I "$JAR" --manifest android/AndroidManifest.xml --java "$B/gen" \
  ${MP3MKR_DEBUG:+--debug-mode} --min-sdk-version 26 --target-sdk-version 34 --version-code "$VC" --version-name "$VN" "$B/res.zip"
# javac from a JDK, or the Eclipse compiler (one jar; runs on a plain Java runtime)
if command -v javac >/dev/null; then JC="javac -nowarn"; else
  ECJ=${ECJ:-$HOME/Android/ecj/ecj.jar}
  [ -f "$ECJ" ] || { mkdir -p "$(dirname "$ECJ")"; get "$ECJ" https://repo1.maven.org/maven2/org/eclipse/jdt/ecj/3.46.100/ecj-3.46.100.jar; }
  JC="java -jar $ECJ -nowarn"
fi
$JC -proc:none -source 8 -target 8 -encoding UTF-8 -bootclasspath "$JAR" -classpath "$BT/core-lambda-stubs.jar" -d "$B/classes" $(find android/src "$B/gen" -name '*.java')
"$BT/d8" --release --min-api 26 --lib "$JAR" --output "$B/dex" $(find "$B/classes" -name '*.class')
python3 - "$B/base.apk" "$B/dex/classes.dex" "$B/apk" <<'EOF'
import sys, zipfile, os
apk, dex, root = sys.argv[1:]
with zipfile.ZipFile(apk, 'a', zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    z.write(dex, 'classes.dex')
    for d, _, fs in os.walk(root):
        for f in sorted(fs):
            p = os.path.join(d, f)
            z.write(p, os.path.relpath(p, root))
EOF
"$BT/zipalign" -f -P 16 4 "$B/base.apk" "$B/aligned.apk"
if [ ! -f "$KS" ]; then
  echo "creating a signing key at $KS (keep it: updates must be signed with the same key)"
  mkdir -p "$(dirname "$KS")"
  keytool -genkeypair -keystore "$KS" -storepass mp3mkr -keypass mp3mkr -alias mp3mkr -keyalg RSA -keysize 3072 \
    -validity 20000 -dname "CN=mp3mkr" >/dev/null 2>&1
fi
mkdir -p dist
"$BT/apksigner" sign --ks "$KS" --ks-pass pass:mp3mkr --key-pass pass:mp3mkr --out dist/mp3mkr.apk "$B/aligned.apk"
rm -f dist/mp3mkr.apk.idsig
"$BT/apksigner" verify dist/mp3mkr.apk && ls -lh dist/mp3mkr.apk

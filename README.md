# mp3mkr

Keeps playlists from **Apple Music**, **Spotify** and **YouTube Music** as fully
tagged MP3 files in a folder — for MP3 players, car stereos and phones.

- Paste a playlist link, pick a folder, press **Sync**.
- Songs come from YouTube, in the explicit version when there is one.
- Title, artist, album, track number, year, genre and cover art are written into each file.
- Songs removed from the playlist are removed from the folder (can be turned off).
- File names: pick a preset or type your own pattern, for example `ar - t` → `Artist - Title.mp3`.
- Each playlist gets its own folder, or its songs go straight into the folder you pick.
- Downloads can be paused and resumed. *Logs* shows every step in detail.
- Checks for changes on a schedule, optionally only on Wi-Fi. It only runs while
  it has something to do; on Android an alarm wakes it for each check.

![mp3mkr](docs/screenshot.png)

## File name codes

| Code | Becomes | Code | Becomes |
|------|---------|------|---------|
| `t`  | title | `n`  | position in the playlist (01, 02, …) |
| `ar` | artist | `tn` | track number on the album |
| `fa` | main artist | `d`  | disc number |
| `a`  | album | `y`  | year |
| `aa` | album artist | `g`  | genre |
| `p`  | playlist name | | |

Codes are whole words; everything else is kept as typed. Text in `'quotes'` is
never replaced. When a value is missing, the separators around it are dropped.

## Download

Get the newest version from **Releases**:

| System  | File          | How to start |
|---------|---------------|--------------|
| Android | `mp3mkr-android.apk` | Open it on the phone and allow installing. Share a playlist to mp3mkr to add it. |
| Windows | `mp3mkr-windows.exe` | Run it once. It adds itself to the Start menu. |
| macOS   | `mp3mkr-macos.zip`   | Open the zip and move *mp3mkr* to Applications. The first time, right-click it → *Open* (or *System Settings → Privacy & Security → Open Anyway*). Runs on Apple Silicon and Intel. |
| Linux   | `mp3mkr-linux.tar.gz` | Extract it and double-click *mp3mkr*. Or in a terminal: `tar xf mp3mkr-linux.tar.gz && ./mp3mkr` |

Everything it needs (yt-dlp, ffmpeg, a JavaScript runtime) is built in.

## Build

Needs Go. `./build.sh` builds all four into `dist/` (Android also needs the
Android SDK build tools; see `android/build-apk.sh`).

Downloading from YouTube may break YouTube's terms of service; use it for music you own or are allowed to copy.
Fonts: [Geist](https://github.com/vercel/geist-font), SIL Open Font License (`fonts/LICENSE-OFL.txt`).

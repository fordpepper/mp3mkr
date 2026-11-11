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
- Saved songs pile up as discs in the empty space at the bottom of the window.
- Folders can be changed any time in *Settings → Files*; the songs move along.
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

**Little disk space?** The *lite* versions (`mp3mkr-lite-linux.tar.gz`, `mp3mkr-lite-windows.exe`,
`mp3mkr-lite-macos.zip`, about 8 MB) have nothing built in. They download the tools into the temp
folder when they start (RAM on many Linux systems) and the system clears them again. Not for Android:
Android only runs programs that come inside the app.

## Run it on a home server (Linux)

`mp3mkr-server-linux-x64.tar.gz` (PCs) or `mp3mkr-server-linux-arm64.tar.gz` (Raspberry Pi and
other ARM boards) run in a terminal and share mp3mkr with every device in the network:

```
tar xf mp3mkr-server-linux-x64.tar.gz && ./mp3mkr-server
```

It prints a link and a QR code. Open the link (or scan the code) on a phone or computer in the same
network. Songs are saved on the server. The link holds a key: anyone with it can use mp3mkr, so keep
it private, and `./mp3mkr-server -new-key` makes a new one. `-port 8080` picks another port. Any
other build does the same with `-serve`.

## Build

Needs Go. `./build.sh` builds everything into `dist/` (Android also needs the
Android SDK build tools; see `android/build-apk.sh`).

Downloading from YouTube may break YouTube's terms of service; use it for music you own or are allowed to copy.
Fonts: [Geist](https://github.com/vercel/geist-font), SIL Open Font License (`fonts/LICENSE-OFL.txt`).

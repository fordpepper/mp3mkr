# mp3mkr

Keeps playlists from **Apple Music**, **Spotify** and **YouTube Music** as fully
tagged MP3 files in a folder — for MP3 players, car stereos and phones.

- Paste a playlist link, pick a folder, press **Sync**.
- Songs come from YouTube: the artist's own studio version, explicit when there is one,
  never a live, festival, karaoke or cover version. Songs found by an older version of
  the search are looked at once more and swapped when a clearly better one turns up.
- Title, artist, album, track number, year, genre and cover art are written into each file.
- Songs removed from the playlist are removed from the folder (can be turned off).
- File names: pick a preset or type your own pattern, for example `ar - t` → `Artist - Title.mp3`.
- Each playlist gets its own folder, or its songs go straight into the folder you pick;
  folders can be changed any time in *Settings → Folders* and the songs move along.
- Downloads can be paused and resumed. *Logs* shows every step in detail.
- Checks for changes on a schedule, optionally only on Wi-Fi. It only runs while
  it has something to do; on Android an alarm wakes it for each check.
- Written in Rust: it uses about 3 MB of memory while it waits.

![mp3mkr](docs/screenshot.png)

## Download

Get the newest version from **Releases**:

| System  | File | How to start |
|---------|------|--------------|
| Android | `mp3mkr-android.apk` | Open it on the phone and allow installing. Share a playlist to mp3mkr to add it. |
| Linux   | `mp3mkr-linux` | `chmod +x mp3mkr-linux && ./mp3mkr-linux` (or *Properties → Allow executing*, then double-click) |
| macOS   | `mp3mkr-macos-apple-silicon` or `mp3mkr-macos-intel` | In Terminal: `chmod +x mp3mkr-macos-*` then open it; the first time *System Settings → Privacy & Security → Open Anyway* |
| Windows | `mp3mkr-windows.exe` | Run it once. It adds itself to the Start menu. |

Everything it needs (yt-dlp, ffmpeg, a JavaScript runtime) is built in.

**Little disk space?** The *lite* versions (`mp3mkr-linux-lite.tar.gz`,
`mp3mkr-macos-lite-apple-silicon.zip`, `mp3mkr-macos-lite-intel.zip`,
`mp3mkr-windows-lite.exe`, 2–4 MB) have nothing built in. They download the tools into
the temp folder when they start (RAM on many Linux systems), and the system clears
them again. Not for Android: Android only runs programs that come inside the app.

## Terminal version

`mp3mkr-terminal-linux-x64`, `mp3mkr-terminal-linux-arm64`, `mp3mkr-terminal-windows.exe`,
`mp3mkr-terminal-macos-apple-silicon` and `mp3mkr-terminal-macos-intel` run only in the
terminal, with everything built in (on Linux and macOS: `chmod +x` it first, like the app).
Started without anything after it, it shows a full-screen view:

- **a** (or just paste a link) adds a playlist, **s** syncs it, **S** syncs all,
  **Enter** shows its songs (**/** searches), **c** checks for changes, **p** pauses
- **m** moves it to another folder, **o** opens the folder, **x** removes it
- **,** settings (the same five tabs as the app), **l** all logs, **?** help, **q** quits

Commands for scripts and servers:

```
mp3mkr-terminal-linux-x64 list                      playlists and whether they are up to date
mp3mkr-terminal-linux-x64 add LINK [FOLDER] -sync   add a playlist and download it
mp3mkr-terminal-linux-x64 sync [NAME…|all]          download what is new, remove what is gone
mp3mkr-terminal-linux-x64 check · songs NAME · logs -f · remove NAME [-delete] · stop
mp3mkr-terminal-linux-x64 preview LINK              which YouTube version each song would get
```

It uses the same playlists and settings as the app. When the app (or the server, with
`-port 47824`) is already running, the terminal shows and drives that one. Every other
version does the same with `-terminal`, for example `./mp3mkr-linux -terminal sync all`.

## Run it on a home server (Linux)

`mp3mkr-linux-server-x64` (PCs) or `mp3mkr-linux-server-arm64` (Raspberry Pi and other
ARM boards) run in a terminal and share mp3mkr with every device in the network:

```
chmod +x mp3mkr-linux-server-x64 && ./mp3mkr-linux-server-x64
```

It prints a link and a QR code. Open the link (or scan the code) on a phone or computer
in the same network. Songs are saved on the server. The server has its own port (47824)
and its own playlists and settings, so it can run next to the normal app.

- **Stop it:** Ctrl+C, `./mp3mkr-linux-server-x64 -stop` from another terminal, or
  *Stop server* in the page's menu.
- **Other devices cannot connect?** A firewall blocks them. With firewalld:
  `sudo firewall-cmd --permanent --add-port=47824/tcp && sudo firewall-cmd --reload`;
  with ufw: `sudo ufw allow 47824/tcp`.
- The link holds a key: anyone with it can use mp3mkr, so keep it private.
  `-new-key` makes a new one; `-port 8080` picks another port. Any other build does
  the same with `-serve`.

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

## Build

Needs Rust (rustup), [zig](https://ziglang.org) and `cargo install cargo-zigbuild`, so one
Linux computer builds for every system. `./build.sh` builds everything into `dist/`;
Android also needs the Android SDK build tools and NDK (see `android/build-apk.sh`).
`cargo test` runs the tests.

Downloading from YouTube may break YouTube's terms of service; use it for music you own or are allowed to copy.
Fonts: [Geist](https://github.com/vercel/geist-font), SIL Open Font License (`fonts/LICENSE-OFL.txt`).

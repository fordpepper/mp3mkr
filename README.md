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
- The top of the page shows six random covers of the ten songs saved last; the rest of the
  screen is a moving wall of all the others. No cover is shown twice. Tap one to find its song.
- The song list shows every cover and can be searched.
- A song that could not get its cover gets one later, when its playlist is checked.
- Light or dark, ten colour palettes in the ⋯ menu, and one made from the six covers. Press **+**
  there to make your own from two colours (click it again to change or delete it). Every
  colour on the page comes from the palette.
- Downloads can be paused and resumed. *Logs* shows every step in detail.
- Checks for changes on a schedule, optionally only on Wi-Fi. It only runs while
  it has something to do; on Android an alarm wakes it for each check.
- Written in Rust: it uses about 3 MB of memory while it waits.

![mp3mkr](docs/screenshot.jpg)

<img src="docs/phone.jpg" alt="mp3mkr on a phone" width="300"> <img src="docs/songs.jpg" alt="The song list with covers and search" width="300">

## Download

Get the newest version from **Releases**. Every system has the same three kinds,
sorted by system:

| System  | Web (tools built in) | Web lite | Terminal lite |
|---------|----------------------|----------|---------------|
| Linux   | `mp3mkr-linux-web` | `mp3mkr-linux-web-lite.tar.gz` | `mp3mkr-linux-terminal-lite` |
| macOS   | `mp3mkr-macos-web` | `mp3mkr-macos-web-lite.zip` | `mp3mkr-macos-terminal-lite` |
| Windows | `mp3mkr-windows-web.exe` | `mp3mkr-windows-web-lite.exe` | `mp3mkr-windows-terminal-lite.exe` |
| Android | `mp3mkr-android.apk` | | |

- **Web** opens mp3mkr in the browser. Everything it needs (yt-dlp, ffmpeg, a
  JavaScript runtime) is built in, so it is big (80–95 MB) and works without downloads.
- **Web lite** is the same in 2–4 MB: it downloads the tools into the temp folder when it
  starts (RAM on many Linux systems), and the system clears them again.
- **Terminal lite** runs only in the terminal (about 4 MB) with a simple numbered menu,
  and gets the tools like web lite.
- **Android:** open the APK on the phone and allow installing. Share a playlist to
  mp3mkr to add it. Everything is built in.

Linux runs on x64 PCs, macOS on Apple Silicon Macs (M1 and newer), Windows on x64 PCs.

How to start them:

- **Linux:** `chmod +x mp3mkr-linux-web && ./mp3mkr-linux-web` (or *Properties → Allow
  executing*, then double-click). The lite one: unpack the `.tar.gz` and start `mp3mkr`.
- **macOS:** in Terminal `chmod +x mp3mkr-macos-web` and open it; the lite one is an app
  in the zip. The first time: *System Settings → Privacy & Security → Open Anyway*.
- **Windows:** run the `.exe` once. The web versions add themselves to the Start menu.

## Terminal version

The `terminal-lite` files run only in the terminal (on Linux and macOS: `chmod +x` it
first). Started without anything after it, it shows a short numbered menu: type a
number and press Enter. You can also just paste a playlist link.

![mp3mkr in the terminal](docs/terminal.png)

Settings has only four things: sound quality, explicit versions, deleting songs that
leave a playlist, and file names. Everything else stays as set in the app.

Commands for scripts and servers:

```
mp3mkr-linux-terminal-lite list                      playlists and whether they are up to date
mp3mkr-linux-terminal-lite add LINK [FOLDER] -sync   add a playlist and download it
mp3mkr-linux-terminal-lite sync [NAME…|all]          download what is new, remove what is gone
mp3mkr-linux-terminal-lite check · songs NAME · logs -f · remove NAME [-delete] · stop
mp3mkr-linux-terminal-lite preview LINK              which YouTube version each song would get
```

It uses the same playlists and settings as the app. When the app (or the server, with
`-port 47824`) is already running, the terminal shows and drives that one. Every other
version does the same with `-terminal`, for example `./mp3mkr-linux-web -terminal sync all`.

## Run it on a home server (Linux)

`mp3mkr-linux-server` (x64 PCs, everything built in) runs in a terminal and shares
mp3mkr with every device in the network:

```
chmod +x mp3mkr-linux-server && ./mp3mkr-linux-server
```

It prints a link and a QR code. Open the link (or scan the code) on a phone or computer
in the same network. Songs are saved on the server. The server has its own port (47824)
and its own playlists and settings, so it can run next to the normal app.

- **Stop it:** Ctrl+C, `./mp3mkr-linux-server -stop` from another terminal, or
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

# mp3mkr

Keeps playlists from **Apple Music**, **Spotify**, **YouTube Music**, **Deezer**,
**SoundCloud** and **TIDAL** as fully tagged MP3 files in a folder — for MP3 players,
car stereos and phones.

- Paste a playlist link once. After that, one button does it all: **check & sync** looks
  at every playlist, downloads what is new and removes what is gone.
- Songs come from YouTube: the artist's own studio version, explicit when there is one,
  never a live, festival, karaoke or cover version. Songs found by an older version of
  the search are looked at once more and swapped when a clearly better one turns up.
  SoundCloud songs come from SoundCloud itself.
- Title, artist, album, track number, year, genre and cover art are written into each file,
  and with *lyrics* on also the words of the song (from [LRCLIB](https://lrclib.net)).
- *Same volume* turns loud songs down, so all of them play about as loud. Like mp3gain it
  changes the MP3 itself without making it anew, so turning it off puts every song back as it was.
- *Copy to* a USB stick or MP3 player: whenever it is plugged in, new songs are copied to it
  and songs that are gone are taken off it. Only files mp3mkr put there are ever touched.
- TIDAL shares only the first 50 songs of a playlist without an account; songs after those
  are not synced.
- A song that is in a playlist twice is in the folder twice (`Song.mp3`, `Song (2).mp3`), so
  the number of songs is the same as in the app.
- Songs removed from the playlist are removed from the folder (can be turned off).
- File names: `Title`, `Artist - Title` or `01 Title`.
- Each playlist gets its own folder, or its songs go straight into the folder you pick;
  folders can be changed any time in *Settings* and the songs move along.
- Covers, names and albums are the ones the service shows for that very song. Songs saved by
  a version before 4.0 get the right cover by themselves the next time their playlist is checked.
- MP3s are made with 320 kbit/s, and loud songs are turned down just enough that nothing
  crackles. Files from before 4.0 were made with more noise: *Download again* on the
  playlist's page replaces them.
- A song that is taken off YouTube stays in your folder. If the playlist has another upload of
  it, that one is used, as YouTube Music does. Otherwise mp3mkr looks for another upload by the
  song's name, which it gets from the Internet Archive. Only songs whose name cannot be found are
  listed as taken off, with the reason YouTube gives.
- A playlist's page lists every song: `[x]` downloaded, `[ ]` not yet, `[!]` failed,
  `[-]` taken off YouTube (with *brackets: remove* these are `✓`, `·`, `!` and `-`). *Songs*
  on the first page lists every song of every playlist.
- When a new version is out, *update* shows up on the first page: it puts the new version in
  place and starts it again. *check for updates* at the bottom of *Settings* looks right away
  and, when there is a newer version, puts it in place by itself. Nothing is changed before
  you choose one of them. On Android the new version is downloaded into the app's cache and
  handed to Android, and the file is deleted as soon as Android has read it, so no APK stays
  on the phone. The first time Android asks to allow "Install unknown apps" for mp3mkr; from
  Android 12 on it can then update without asking again.
- The page in the browser is the terminal version's own screen: it looks the same and works
  the same, with the keyboard, or with clicks, taps, the mouse wheel and swipes. Nothing on it
  moves. Fourteen colour palettes (terminal, light, Arch, one made from your newest covers, …)
  and your own two colours. The terminal has them too, without light and covers, when it
  shows more than its own 16 colours.
- *brackets: remove* takes the (…) and […] parts off song names, like `(feat. …)` or
  `[Radio Edit]`: "Paper Hearts (feat. Mira Holt)" becomes `Paper Hearts.mp3`, with
  that title in the tags too. Existing files are renamed; a song a playlist has twice is
  `Name.mp3` and `Name 2.mp3`. *keep* (the first choice) puts everything back.
- Song lists can be searched. Downloads can be paused.
- Checks for changes on a schedule, optionally only on Wi-Fi. It only runs while
  it has something to do; on Android an alarm wakes it for each check.
- Written in Rust. On Linux it waits with less than 1 MB of memory (see [Memory](#memory)).
- More at [fordpepper.github.io/mp3mkr](https://fordpepper.github.io/mp3mkr/).

![mp3mkr](docs/screenshot.jpg)

<img src="docs/phone.jpg" alt="mp3mkr on a phone" width="300"> <img src="docs/songs.jpg" alt="Every song of every playlist on a phone" width="300">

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
- **Terminal lite** runs only in the terminal (about 4 MB) with one screen for the keyboard,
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
first). Started without anything after it, it shows one screen: paste a playlist link and
press Enter. It is used with the keyboard and can do everything the page can; the page is this
same screen.

![mp3mkr in the terminal](docs/terminal.png) ![A playlist's songs](docs/terminal-songs.png)

| Key | What it does |
|-----|--------------|
| Tab, ↑ ↓ | move from row to row, and through the songs (also Page Up/Down, Home, End) |
| Enter | on *check & sync*: look at every playlist and download what is new; on the link: add it; on a playlist: open it; on *redo*, *open* and so on: run it |
| ← → | pick what to run, or change a setting (or type the choice, like `192`) |
| Esc | back to the first page; there it quits (the page stays open) |
| Ctrl+C | quit |
| Click, tap, wheel, swipe | on the page: pick a row, a choice or a button; scroll through the songs |

A playlist's page has check & sync, redo (songs from older versions again, for the better
sound), open, remove, delete, its folder and the list of its songs. *Settings* has the
automatic checks (every so many minutes, at a time of day), what happens with changes, sound
quality, covers, file names, brackets, lyrics, same volume, copy to, the colours and *quit*. With *when closed: keep checking*, a copy without a screen goes on after you quit;
`stop` ends it.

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

## Memory

On Linux, mp3mkr waits with less than 1 MB of memory. After half a minute with nothing to do,
it starts itself anew in the same process as a small waiter: that keeps only the port (and in the
terminal, the screen as it is) and gives back the rest. Every 3 seconds the waiter looks for a
visitor on the port, a key or a new size of the terminal, the time of the next check and the USB
stick; then all of mp3mkr is back in a few milliseconds and goes on where it was.

| Measured on Linux 7.3, x64 (`VmRSS` in `/proc/PID/status`) | Memory |
|---|---|
| Waiting in the background, as the server, or with the page closed | 216 kB |
| Waiting with the terminal screen open | 300 kB |
| An empty Rust program that only sleeps (static, musl), for comparison | 352–372 kB |
| Checking, downloading, or while you use it | 4–8 MB |

Why not less: when code runs, Linux maps it 64 kB at a time (16 pages, "fault-around"), so even
the tiny waiting loop costs 64 kB of code. The rest is the program's writable data (about 70 kB),
its stack and a little heap. On macOS and Windows mp3mkr waits as before, with about 3 MB.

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
  *quit* in the page's settings (Enter twice).
- **Other devices cannot connect?** A firewall blocks them. With firewalld:
  `sudo firewall-cmd --permanent --add-port=47824/tcp && sudo firewall-cmd --reload`;
  with ufw: `sudo ufw allow 47824/tcp`.
- The link holds a key: anyone with it can use mp3mkr, so keep it private.
  `-new-key` makes a new one; `-port 8080` picks another port. Any other build does
  the same with `-serve`.

## Build

Needs Rust (rustup), [zig](https://ziglang.org) and `cargo install cargo-zigbuild`, so one
Linux computer builds for every system. `./build.sh` builds everything into `dist/`;
Android also needs the Android SDK build tools and NDK (see `android/build-apk.sh`).
`cargo test` runs the tests.

Downloading from YouTube may break YouTube's terms of service; use it for music you own or are allowed to copy.
Font: [Adwaita Mono](https://gitlab.gnome.org/GNOME/adwaita-fonts), SIL Open Font License (`fonts/LICENSE-OFL.txt`).

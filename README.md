# mp3mkr

Keeps playlists from **Apple Music**, **Spotify** and **YouTube Music** as fully
tagged MP3 files in a folder — for MP3 players, car stereos and phones.

- Paste a playlist link, pick a folder, press **Sync**.
- Songs come from YouTube, in the explicit version when there is one.
- Title, artist, album, track number, year, genre and cover art are written into each file.
- Songs removed from the playlist are removed from the folder (can be turned off).
- Checks for changes on a schedule, also in the background, optionally only on Wi-Fi.

## Download

Get the newest version from **Releases**:

| System  | File          | How to start |
|---------|---------------|--------------|
| Linux   | `mp3mkr`      | Make it executable and run it once. It adds itself to your app menu. |
| Windows | `mp3mkr.exe`  | Run it once. It adds itself to the Start menu. |
| Android | `mp3mkr.apk`  | Open it on the phone and allow installing. Share a playlist to mp3mkr to add it. |

Everything it needs (yt-dlp, ffmpeg, a JavaScript runtime) is built in.

## Build

Needs Go. `./build.sh` builds all three into `dist/` (Android also needs the
Android SDK build tools; see `android/build-apk.sh`).

Downloading from YouTube may break YouTube's terms of service; use it for music you own or are allowed to copy.
Fonts: [Geist](https://github.com/vercel/geist-font), SIL Open Font License (`fonts/LICENSE-OFL.txt`).

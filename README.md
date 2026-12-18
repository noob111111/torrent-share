# Torrent Share

A local-first desktop app for creating a torrent from a file or folder, sharing its magnet link, and controlling how long it seeds. The desktop shell and torrent engine are Rust (Tauri 2 and librqbit); the interface is a small Vite frontend.

## Run it

You need Rust and Cargo, Node.js with npm, and the platform prerequisites for [Tauri 2](https://v2.tauri.app/start/prerequisites/). On Windows, install the Microsoft C++ Build Tools and WebView2 Runtime.

```powershell
npm.cmd install
npm.cmd run tauri dev
```

Create a distributable installer with:

```powershell
npm.cmd run tauri build
```

Rust unit tests:

```powershell
cargo test -p torrent-share
```

## Using the app

1. Pick a file or folder. Files are hashed and served in place; Torrent Share does not copy their contents to a server.
2. Add tracker URLs individually, or import a newline-separated tracker list over HTTPS. The default list address is the `trackers_best.txt` list published by ngosang. Imported URLs are validated before they are saved.
3. Choose a peer limit, optional upload cap, and torrent piece size. DHT discovery is off by default.
4. Read and accept the network visibility notice, then create the torrent. Copy the magnet link to share it.
5. Use **Stop seeding** at any time. **New share** stops the torrent session and clears its in-app state; your original files are left untouched.

The app handles one share at a time. Tracker URLs and settings are stored in the app's local webview storage.

## Privacy and networking

Torrent Share hashes content locally. It does not send file contents to an app server; data is transferred only to peers over BitTorrent. A tracker receives your public IP address when contacted, and peers can see the IPs of other connected peers. Anyone who receives the magnet link may be able to access the content while you are seeding. DHT is disabled by default; enabling it shares peer-discovery information with the DHT network. The app does not currently create private/encrypted torrents or anonymize BitTorrent traffic. Share only content you have permission to distribute.

Tracker-list downloads require HTTPS, reject redirects and non-public host addresses, and are limited to 2 MB. This restriction applies only to downloading a tracker list; custom tracker URLs can use HTTP, HTTPS, or UDP.

## Implementation notes

- `librqbit` creates the torrent and starts the seeder from the selected path.
- Upload speed, cumulative uploaded bytes, content size, and share ratio are read from live torrent statistics. The ratio is `uploaded bytes / total content bytes × 100`; zero-size content reports 0%.
- The UI polls status once per second. It needs to remain open while the share is active.

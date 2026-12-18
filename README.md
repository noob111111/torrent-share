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

For a single Windows executable without an installer, build with:

```powershell
npm.cmd run build:portable
```

The executable is `target\release\torrent-share.exe` from the repository root. It does not bundle the WebView2 runtime, so the Microsoft Edge WebView2 Evergreen Runtime must already be installed. Settings and session data stay in the normal per-user app-data folder; this is a single-file launch option, not a fully self-contained or removable-drive profile.

Rust unit tests:

```powershell
cargo test -p torrent-share
```

Frontend tests:

```powershell
npm.cmd test
```

## Using the app

1. Pick a file or folder. Its total size is shown before you create the torrent. Files are hashed and served in place; Torrent Share does not copy their contents to a server.
2. In **Settings**, add tracker URLs individually or paste a plain-text HTTPS `.txt` list URL into the tracker field to fetch and add its tracker URLs separately. The default list address is the `trackers_best.txt` list published by ngosang.
3. Configure peer connections, upload speed cap, piece size, DHT discovery, optional UPnP port forwarding, and optionally a short magnet link. Open a setting’s **i** button for a detailed explanation of speed, network exposure, and tradeoffs. A short link omits trackers and therefore requires DHT support on both sides.
4. Read and accept the network visibility notice, then create the torrent. Copy the magnet link to share it.
5. Use **Stop seeding** at any time. **Clear** stops the torrent session and clears its in-app state; your original files are left untouched.

The app handles one share at a time. Tracker URLs and settings are stored in the app's local webview storage. The Help tab contains the quick start and troubleshooting notes; it is not shown on the Share tab.

The Share tab lists connected peer IP addresses and ports while the torrent is active. If enabled in Settings, a short magnet link omits trackers and relies on DHT, which must also be enabled in the downloader's client.

If you select the running portable Torrent Share executable itself, the app makes a temporary writable copy in its app-data folder and seeds that copy to avoid Windows' executable file lock. The copy is removed when you clear the share or close the app; the original executable is not modified.

## Privacy and networking

Torrent Share hashes content locally. It does not send file contents to an app server; data is transferred only to peers over BitTorrent. A tracker receives your public IP address when contacted, and peers can see the IPs of other connected peers. The app shows connected peer addresses locally while seeding. Anyone who receives the magnet link may be able to access the content while you are seeding. DHT is disabled by default; enabling it shares peer-discovery information with the DHT network. UPnP port forwarding is enabled by default to improve inbound peer connections when the router supports it; it can make the torrent listening port reachable from the internet while seeding. Disable it in Settings if you do not want the app to ask your router to create a port mapping. Short magnet links omit tracker URLs and depend on DHT for discovery. The app does not create private/encrypted torrents or anonymize BitTorrent traffic. Share only content you have permission to distribute.

Tracker-list downloads require HTTPS, reject redirects and non-public host addresses, and are limited to 2 MB. This restriction applies only to downloading a tracker list; custom tracker URLs can use HTTP, HTTPS, or UDP.

## Implementation notes

- `librqbit` creates the torrent and starts the seeder from the selected path.
- Upload speed, cumulative uploaded bytes, content size, and share ratio are read from live torrent statistics. The ratio is `uploaded bytes / total content bytes × 100`; zero-size content reports 0%.
- If a downloader remains at “requesting info,” make sure the app is actively seeding, the complete magnet link was copied, at least one tracker or DHT is enabled, and the app is allowed through the firewall. UPnP can help with incoming connections but cannot overcome every VPN, NAT, or firewall configuration.
- The UI polls status once per second. It needs to remain open while the share is active.

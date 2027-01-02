# Torrent Share

A local-first desktop app for creating a torrent from a file or folder, sharing its magnet link, and controlling how long it seeds. The desktop shell and torrent engine are Rust (Tauri 2 and librqbit); the interface is a small Vite frontend.

## License

Torrent Share is distributed under the MIT License; see [LICENSE](LICENSE). Third-party dependencies remain subject to their own licenses.

## Features

- Create and seed a torrent from a file or folder, with local content-size and file-check progress.
- Temporarily test a received magnet link in the **Receiving** tab, with live metadata, peer, download, and error status. This diagnostic workflow is not intended to ship in version 1.0.
- Share either a magnet link or a downloadable `.torrent` file.
- Drag one file or folder onto the Share tab to select it.
- Configure individual trackers or import a plain-text tracker list. The default setup includes four public trackers, DHT, local peer discovery, UPnP, and TCP port 6881 to help peers find and connect to each other.
- See current peer addresses, upload speed, total uploaded data, and upload ratio.
- Keep a local JSON Lines log of peer addresses that receive data. The log survives app restarts and share clearing.
- Optional Debug mode writes detailed Rust/torrent-engine traces and app errors to `log.txt` for diagnosing peer discovery and downloads.
- Use a dark desktop UI with separate Share, Settings, and Help tabs, including detailed setting explanations.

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

1. Pick a file or folder, or drag one onto the Share tab. Its total size is shown before you create the torrent. Files are hashed and served in place; Torrent Share does not copy their contents to a server.
2. In **Settings**, add tracker URLs individually or paste a plain-text HTTPS `.txt` list URL into the tracker field to fetch and add its tracker URLs separately. The default list address is the `trackers_best.txt` list published by ngosang.
3. Configure peer connections, upload speed cap, piece size, DHT discovery, optional UPnP port forwarding, and optionally a short magnet link. Open a setting’s **i** button for a detailed explanation of speed, network exposure, and tradeoffs. A short link omits trackers and therefore requires DHT support on both sides.
4. Read and accept the network visibility notice, then create the torrent. Copy the magnet link or save a `.torrent` file to share it.
5. Use **Stop seeding** at any time. **Clear** stops the torrent session and clears its in-app state; your original files are left untouched.

The app handles one share at a time. Tracker URLs and transfer settings are stored in the app's local webview storage; the Debug mode preference is stored in the native app-data folder so it can be applied before the UI loads. The Help tab contains the quick start and troubleshooting notes; it is not shown on the Share tab.

### Temporary receiver diagnostics

Open **Receiving**, paste a friend's magnet link, choose a download folder, and confirm the network-visibility notice before starting. Torrent peers and trackers can see your IP address. The status panel distinguishes waiting for magnet metadata, finding peers, connecting, downloading, completion, and errors; it also shows the content size once metadata arrives, progress, download speed, and peer counts. Stop the receiver at any time.

Recent receiver activity is saved to `receiving-log.txt` in the app's per-user data folder and shown in the tab. It records status changes and a 10-second heartbeat, including the info hash, torrent name, size/progress, speed, peer counts, and engine errors. Turn on **Settings → Debug mode** before testing to capture more detailed torrent-engine and network traces in `log.txt`. Review either log before sharing it: paths, info hashes, IP addresses, tracker URLs, and network errors can be sensitive. The Receiving tab is temporary troubleshooting tooling, not a promised version 1.0 feature.

To investigate a friend stuck at “requesting info” or a download that stays at 0%, open **Settings → Debug logging** and turn on **Debug mode**. The app restarts, enabling detailed logging before startup, then you can reproduce the issue. Restarting stops any active sending or receiving transfer, which you will need to start again. Turn Debug mode off when finished; that also restarts the app and stops logging. Send the resulting `log.txt` to whoever is helping diagnose it. Portable builds put the file beside the executable; installed builds put it on the Desktop. If that folder cannot be written, the app tries the other location. The log appends across runs and is not automatically deleted. It can contain local file paths, tracker URLs, torrent info hashes, peer IP addresses, network errors, and detailed torrent-engine activity; review it for information you do not want to share.

The Share tab lists currently connected peer IP addresses and ports. Its bottom **Peer download log** panel is collapsed by default and shows known peer IPs with observed upload totals, record counts, and last-seen times when expanded. You can give each IP a name and assign multiple IPs to the same group (for example, when a person has a dynamic IP). Names and groups are saved locally in the app's webview storage. The panel also shows the log file path and a button to copy it. The app checks live peer upload counters every 10 ms and appends an address, timestamp, torrent name, and bytes observed once a peer has received data. The file is stored in Torrent Share's per-user app-data folder and remains after clearing a share or closing the app.

The peer log is best-effort: it records a peer after the engine reports uploaded bytes, not when a download completes. A peer that disconnects before the next counter check might not be recorded, and the log cannot confirm that a peer downloaded the whole file. Saving a `.torrent` file creates standard metainfo with the same info hash and tracker list as the magnet. A short magnet link omits trackers and relies on DHT, which must also be enabled in the downloader's client.

If a selected file cannot be opened in read/write mode by the torrent engine (for example, the running app executable or a read-only file), the app makes a temporary copy in its app-data folder and seeds that copy. The copy is removed when you clear the share or close the app; the original content is not changed. This fallback uses additional local disk space equal to the selected content.

## Privacy and networking

Torrent Share hashes content locally. It does not send file contents to an app server; data is transferred only to peers over BitTorrent. A tracker receives your public IP address when contacted, and peers can see the IPs of other connected peers. Peer addresses for detected uploads are saved locally without automatic expiry in `peer-downloads.jsonl` under the per-user app-data folder; the Share tab shows the latest 100 and provides a copy-path button. Remove that log file yourself if you want to delete its history. Anyone who receives the magnet link or `.torrent` file may be able to access the content while you are seeding. DHT and four public trackers are enabled by default to make discovery work out of the box; DHT shares peer-discovery information publicly, and trackers can see your IP address. UPnP port forwarding is enabled by default to improve inbound peer connections when the router supports it; it can make TCP port 6881 reachable from the internet while seeding. Disable it in Settings if you do not want the app to ask your router to create a port mapping. Short magnet links omit tracker URLs and depend on DHT for discovery. The app does not create private/encrypted torrents or anonymize BitTorrent traffic. Share only content you have permission to distribute.

Tracker-list downloads require HTTPS, reject redirects and non-public host addresses, and are limited to 2 MB. This restriction applies only to downloading a tracker list; custom tracker URLs can use HTTP, HTTPS, or UDP.

## Implementation notes

- `librqbit` creates the torrent and starts the seeder from the selected path. Unlike libtorrent's `seed_mode`, librqbit opens the selected data in read/write mode; Torrent Share stages a temporary local copy when that open would fail.
- librqbit 9.1.0 can append an extra SHA-1 piece hash when the total content size is an exact multiple of the chosen piece size. Torrent Share removes hashes beyond the content-derived piece count before seeding and exporting the torrent, so libtorrent-based clients accept the metadata.
- Upload speed, cumulative uploaded bytes, content size, and share ratio are read from live torrent statistics. The ratio is `uploaded bytes / total content bytes × 100`; zero-size content reports 0%.
- If a downloader remains at “requesting info,” make sure the app is actively seeding, the complete magnet link or `.torrent` file was shared, the TCP peer port 6881 is not in use by another app, and Torrent Share is allowed through the firewall. UPnP can help with incoming connections but cannot overcome every VPN, NAT, or firewall configuration.
- When testing the other side in the temporary Receiving tab, a status stuck at “Requesting metadata” means the magnet hash is known but torrent metadata has not arrived from a peer. Compare the receiver's `receiving-log.txt` with Debug mode's `log.txt`; synthetic DNS results such as `198.18.x.x` or `2001:2::` may indicate fake-IP DNS/proxy/VPN behavior, but do not by themselves identify the responsible network software.
- The UI polls status once per second. It needs to remain open while the share is active.

# Torrent Share

A local-first desktop app for creating a torrent from a file or folder, sharing its magnet link, and controlling how long it seeds. The Tauri shell and torrent creation run in Rust. The Windows test build uses a bundled libtorrent worker for network transfers.

## Windows compatibility preview

[Download the portable ZIP](https://github.com/noob111111/torrent-share/releases/download/sharing-preview-1/Torrent-Share-Windows-preview-1.zip) and extract it before running Torrent-Share-Unified.exe. This test build is based on 0.3.5.

The main goal is compatibility with standard BitTorrent clients. **Receive** is an optional diagnostic tool. Friends can use their usual client without installing this application.

1. Start a share with Debug mode enabled. Keep it running and use the same file and settings throughout the test.
2. Try the full magnet in the usual client first, then the exported .torrent from the same share.
3. If it stalls, try the same link in **Receive**. Choose a destination and compare the hash prefix against the sender log. Receive uses a separate subfolder per attempt, records receiver-log.txt there, and stops seeding after completion. Stopping leaves partial files on disk.
4. Review both logs for personal information before sharing them privately. They can contain IP addresses. Do not post raw logs publicly.

Local transfer tests passed. Internet connectivity and compatibility with individual third-party clients still need verification.

## Features

- Create and seed a torrent from a file or folder, with local content-size and file-check progress.
- Share either a magnet link or a downloadable `.torrent` file.
- Drag one file or folder onto the Share tab to select it.
- Configure individual trackers or import a plain-text tracker list. The default setup includes four public trackers, DHT, local peer discovery, UPnP, and TCP port 6881 to help peers find and connect to each other.
- See current peer addresses, upload speed, total uploaded data, and upload ratio.
- Keep a local JSON Lines log of peer addresses that receive data. The log survives app restarts and share clearing.
- Use separate Share, Receive, Settings, and Help tabs with explanations for the available settings.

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
3. Configure peer connections, upload speed cap, piece size, DHT discovery, and optional UPnP port forwarding. Open a setting’s **i** button for a detailed explanation of speed, network exposure, and tradeoffs. The full magnet includes the configured trackers. Short magnet links omit trackers and need DHT on both ends.
4. Read and accept the network visibility notice, then create the torrent. Copy the magnet link or save a `.torrent` file to a new path to share it.
5. Use **Stop seeding** at any time. **Clear** stops the torrent session and clears its in-app state; your original files are left untouched.

The app handles one share at a time. Tracker URLs and settings are stored in the app's local webview storage. The Help tab contains the quick start and troubleshooting notes; it is not shown on the Share tab.

The Share tab lists currently connected peer IP addresses and ports. Its bottom **Peer download log** panel is collapsed by default and shows known peer IPs with observed upload totals, record counts, and last-seen times when expanded. You can give each IP a name and assign multiple IPs to the same group (for example, when a person has a dynamic IP). Names and groups are saved locally in the app's webview storage. The panel also shows the log file path and a button to copy it. The app checks live peer upload counters every 10 ms and appends an address, timestamp, torrent name, and bytes observed once a peer has received data. The file is stored in Torrent Share's per-user app-data folder and remains after clearing a share or closing the app.

The peer log is best-effort: it records a peer after the engine reports uploaded bytes, not when a download completes. A peer that disconnects before the next counter check might not be recorded, and the log cannot confirm that a peer downloaded the whole file. Saving a `.torrent` file creates standard metainfo with the same info hash and tracker list as the full magnet. When the tracker list is empty, the downloader's client also needs DHT to find the share.

If a selected file cannot be opened in read/write mode by the torrent engine (for example, the running app executable or a read-only file), the app makes a temporary copy in its app-data folder and seeds that copy. The copy is removed when you clear the share or close the app; the original content is not changed. This fallback uses additional local disk space equal to the selected content.

## Privacy and networking

Torrent Share hashes content locally. It does not send file contents to an app server; data is transferred only to peers over BitTorrent. A tracker receives your public IP address when contacted, and peers can see the IPs of other connected peers. Peer addresses for detected uploads are saved locally without automatic expiry in `peer-downloads.jsonl` under the per-user app-data folder; the Share tab shows the latest 100 and provides a copy-path button. Remove that log file yourself if you want to delete its history. Anyone who receives the magnet link or `.torrent` file may be able to access the content while you are seeding. DHT and four public trackers are enabled by default to make discovery work out of the box; DHT shares peer-discovery information publicly, and trackers can see your IP address. UPnP port forwarding is enabled by default to improve inbound peer connections when the router supports it; it can make TCP port 6881 reachable from the internet while seeding. Disable it in Settings if you do not want the app to ask your router to create a port mapping. The app does not create private/encrypted torrents or anonymize BitTorrent traffic. Share only content you have permission to distribute.

Tracker-list downloads require HTTPS, reject redirects and non-public host addresses, and are limited to 2 MB. This restriction applies only to downloading a tracker list; custom tracker URLs can use HTTP, HTTPS, or UDP.

## Implementation notes

- `librqbit` creates the torrent and starts the seeder from the selected path. Unlike libtorrent's `seed_mode`, librqbit opens the selected data in read/write mode; Torrent Share stages a temporary local copy when that open would fail.
- librqbit 9.1.0 can append an extra SHA-1 piece hash when the total content size is an exact multiple of the chosen piece size. Torrent Share removes hashes beyond the content-derived piece count before seeding and exporting the torrent, so libtorrent-based clients accept the metadata.
- Upload speed, cumulative uploaded bytes, content size, and share ratio are read from live torrent statistics. The ratio is `uploaded bytes / total content bytes × 100`; zero-size content reports 0%.
- If a downloader remains at “requesting info,” make sure the app is actively seeding, the complete magnet link or `.torrent` file was shared, the TCP peer port 6881 is not in use by another app, and Torrent Share is allowed through the firewall. UPnP can help with incoming connections but cannot overcome every VPN, NAT, or firewall configuration.
- The UI polls status once per second. It needs to remain open while the share is active.


### Windows libtorrent build

This variant keeps the Rust metainfo generator and uses a bundled Python libtorrent worker for seeding. It uses TCP and uTP, requests UPnP and NAT-PMP when router mapping is enabled, and chooses another port if 6881 is busy. Build in a clean Windows Python environment from the repository root.

```powershell
python -m pip install libtorrent==2.1.3 pyinstaller==6.22.3
python -m PyInstaller --onefile --distpath target/worker --workpath target/worker-build --specpath target/worker-spec src-tauri/seeder.py
$env:TORRENT_SHARE_SEEDER = (Resolve-Path target/worker/seeder.exe).Path
npm.cmd run build:portable
```

Only use a trusted worker binary. The app stores it in the per-user app data directory and controls it through private pipes. The worker exits when the share is cleared or the application closes. Without this build variable, the default seeding backend is librqbit.

### Debug mode

Enable **Settings → Debug mode** before starting a share to capture listener and router setup. You can also turn it on during a transfer. The switch starts off each time the app opens. The displayed path points to `log.txt` beside the standalone executable or on your Desktop when installed with the bundled `installed.marker` resource. Existing logs are appended to. Turning the switch off ends collection and leaves the file in place.

In the libtorrent build, reproduce the problem for about two minutes and compare the sender events below. Timestamps use Unix milliseconds. The log samples repeated events and includes periodic status snapshots. A missing event alone cannot prove where the connection failed.

- For a magnet, check tracker replies and errors, DHT nodes, port mappings, peer connections and handshakes. An incoming `UT_METADATA` request followed by outgoing metadata data means the sender attempted a reply. Only the receiver can confirm receipt.
- For a .torrent file, metadata exchange is unnecessary. Look for `INTERESTED`, `UNCHOKE`, an incoming `REQUEST`, disk reads, `block_uploaded_alert` and increasing payload bytes. Check disconnections and storage errors if progress stops.
- The native librqbit build logs share settings, peer snapshots, progress and export status. Detailed protocol alerts require the libtorrent build.

The log may identify peers, local interfaces, tracker hosts and a torrent hash prefix. Review before sharing. It stays local and grows while enabled. Keep it outside the content being shared.

### Network adapter

In the Windows libtorrent build, open **Settings → Connection & speed → Network adapter** before creating a share. Automatic uses all interfaces. Selecting an active IPv4 address sets libtorrent's listener and outgoing interface to that address for the share. Clear the share to change it. Use Refresh after changing networks. The app starts in Automatic mode each time you open it.

A direct connection can reveal your public IP to trackers and peers. Windows routing, DNS and VPN rules may still affect connectivity. This setting does not change system routes or VPN configuration. With Debug mode enabled, check the heartbeat's `listen_interfaces` and `outgoing_interfaces` and the `listen_succeeded_alert` records.

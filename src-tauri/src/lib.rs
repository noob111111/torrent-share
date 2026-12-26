mod adapters;
mod diagnostics;
mod worker;
enum Engine {
    Native(ActiveShare),
    Libtorrent(worker::Worker),
}

use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::Write,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use librqbit::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerMode, ListenerOptions, ManagedTorrent, Session,
    SessionOptions, limits::LimitsConfig,
};
use serde::Serialize;
use tauri::{Manager, State};
use url::Url;

const DEFAULT_PEER_PORT: u16 = 6881;
const MAX_TRACKER_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRACKERS: usize = 200;
const MAX_UPLOAD_LIMIT_KIB: u32 = 100_000;
const ALLOWED_PIECE_LENGTHS: [u32; 4] = [262_144, 1_048_576, 4_194_304, 16_777_216];

#[derive(Default)]
struct AppState {
    source: std::sync::Mutex<Option<PathBuf>>,
    share: tokio::sync::Mutex<Option<Engine>>,
}

struct ActiveShare {
    session: Arc<Session>,
    torrent: Arc<ManagedTorrent>,
    magnet: String,
    torrent_bytes: Arc<Vec<u8>>,
    peer_log_error: Arc<std::sync::Mutex<Option<String>>>,
    peer_log_task: tokio::task::JoinHandle<()>,
    name: String,
    staged_source: Option<PathBuf>,
}

impl Drop for ActiveShare {
    fn drop(&mut self) {
        self.peer_log_task.abort();
        if let Some(path) = self.staged_source.take() {
            let _ = remove_staged_source(&path);
        }
    }
}

#[derive(Clone, Serialize)]
struct ShareSnapshot {
    name: String,
    magnet: String,
    peer_port: Option<u16>,
    peers: Vec<PeerSnapshot>,
    uploaded_bytes: u64,
    uploaded_human: String,
    total_bytes: u64,
    total_human: String,
    ratio_percent: f64,
    check_progress_percent: u8,
    temporary_copy: bool,
    peer_log_error: Option<String>,
    upload_speed: String,
    paused: bool,
    status_label: String,
    error: Option<String>,
}

#[derive(Clone, Serialize)]
struct PeerSnapshot {
    address: String,
    uploaded_human: String,
}

#[derive(Clone, Serialize, serde::Deserialize)]
struct PeerDownloadLogEntry {
    timestamp_unix_ms: u64,
    address: String,
    #[serde(default)]
    ip: String,
    torrent_name: String,
    uploaded_bytes: u64,
}

#[derive(Clone, Serialize)]
struct PeerDownloadPeer {
    ip: String,
    latest_address: String,
    record_count: usize,
    uploaded_bytes: u64,
    last_seen_unix_ms: u64,
}

#[derive(Serialize)]
struct PeerDownloadLogSnapshot {
    entries: Vec<PeerDownloadLogEntry>,
    peers: Vec<PeerDownloadPeer>,
    total_entries: usize,
    path: String,
}

fn peer_ip(address: &str) -> String {
    address
        .parse::<SocketAddr>()
        .map(|socket| socket.ip().to_string())
        .unwrap_or_else(|_| address.to_string())
}

#[derive(Serialize)]
struct SourceInfo {
    name: String,
    size_bytes: u64,
    size_human: String,
}

fn parse_tracker_list(input: &str) -> Result<Vec<String>, String> {
    let mut trackers = Vec::new();
    for (line_number, raw_line) in input.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let url = Url::parse(line)
            .map_err(|_| format!("Line {} is not a valid tracker URL.", line_number + 1))?;
        if !matches!(url.scheme(), "http" | "https" | "udp")
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(format!(
                "Line {} must be an HTTP, HTTPS, or UDP tracker URL without credentials or a fragment.",
                line_number + 1
            ));
        }
        let normalized = url.to_string();
        if !trackers.contains(&normalized) {
            trackers.push(normalized);
            if trackers.len() > MAX_TRACKERS {
                return Err(format!(
                    "A tracker list can contain at most {MAX_TRACKERS} unique URLs."
                ));
            }
        }
    }
    if trackers.is_empty() {
        return Err("No valid tracker URLs were found.".to_string());
    }
    Ok(trackers)
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_ipv4(ip),
        IpAddr::V6(ip) => is_public_ipv6(ip),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || octets[0] == 0
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 0)
        || (octets[0] == 198 && (18..=19).contains(&octets[1])))
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || ip
            .to_ipv4_mapped()
            .is_some_and(|mapped| !is_public_ipv4(mapped)))
}

async fn fetch_tracker_list(url: &str) -> Result<Vec<String>, String> {
    let parsed =
        Url::parse(url).map_err(|_| "Enter a valid HTTPS tracker-list URL.".to_string())?;
    if parsed.scheme() != "https"
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("Tracker lists must use HTTPS and cannot include credentials.".to_string());
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| "The tracker-list URL has no host.".to_string())?;
    let port = parsed.port_or_known_default().unwrap_or(443);
    let addresses: Vec<SocketAddr> = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => vec![SocketAddr::new(IpAddr::V4(ip), port)],
        Some(url::Host::Ipv6(ip)) => vec![SocketAddr::new(IpAddr::V6(ip), port)],
        _ => tokio::net::lookup_host((host, port))
            .await
            .map_err(|error| format!("Could not resolve the tracker-list host: {error}"))?
            .collect(),
    };
    if addresses.is_empty() || addresses.iter().any(|address| !is_public_ip(address.ip())) {
        return Err("The tracker-list host must resolve only to public IP addresses.".to_string());
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, &addresses)
        .build()
        .map_err(|error| format!("Could not prepare a secure request: {error}"))?;
    let response = client
        .get(parsed)
        .send()
        .await
        .map_err(|error| format!("Could not fetch the tracker list: {error}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "The tracker-list server returned {}.",
            response.status()
        ));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_TRACKER_LIST_BYTES as u64)
    {
        return Err("The tracker list is larger than the 2 MB safety limit.".to_string());
    }
    let mut stream = response.bytes_stream();
    let mut content = Vec::new();
    while let Some(chunk) = futures_util::StreamExt::next(&mut stream).await {
        let chunk = chunk.map_err(|error| format!("Could not read the tracker list: {error}"))?;
        if content.len().saturating_add(chunk.len()) > MAX_TRACKER_LIST_BYTES {
            return Err("The tracker list is larger than the 2 MB safety limit.".to_string());
        }
        content.extend_from_slice(&chunk);
    }
    let text = String::from_utf8(content)
        .map_err(|_| "The tracker list is not valid UTF-8 text.".to_string())?;
    parse_tracker_list(&text)
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1_000.0 && unit < UNITS.len() - 1 {
        value /= 1_000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

fn ratio_percent(uploaded: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        uploaded as f64 / total as f64 * 100.0
    }
}

fn magnet_link(created: &librqbit::CreateTorrentResult) -> String {
    let mut link = format!("magnet:?xt=urn:btih:{}", created.info_hash().as_string());
    for tracker in created.as_magnet().trackers {
        link.push_str("&tr=");
        link.extend(url::form_urlencoded::byte_serialize(tracker.as_bytes()));
    }
    link
}

fn serialize_compatible_torrent(
    created: &mut librqbit::CreateTorrentResult,
    total_bytes: u64,
) -> Result<Vec<u8>, String> {
    let piece_length = u64::from(created.meta.info.data.piece_length);
    if piece_length == 0 {
        return Err("The torrent engine returned an invalid piece size.".to_string());
    }

    let expected_piece_count =
        total_bytes / piece_length + u64::from(total_bytes % piece_length != 0);
    let expected_hash_bytes = expected_piece_count
        .checked_mul(20)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "The torrent has too many pieces to serialize.".to_string())?;
    let pieces = created.meta.info.data.pieces.as_ref();
    if pieces.len() % 20 != 0 {
        return Err("The torrent engine returned incomplete piece hashes.".to_string());
    }
    if pieces.len() < expected_hash_bytes {
        return Err(format!(
            "The torrent engine produced {} piece hashes, but this content needs {}. No torrent was started.",
            pieces.len() / 20,
            expected_piece_count
        ));
    }
    if pieces.len() > expected_hash_bytes {
        created.meta.info.data.pieces = pieces[..expected_hash_bytes].to_vec().into();
    }

    let mut raw_info = Vec::new();
    librqbit_bencode::bencode_serialize_to_writer(&created.meta.info.data, &mut raw_info)
        .map_err(|error| format!("Could not serialize torrent info: {error}"))?;
    created.meta.info.raw_bytes = raw_info.into();

    let torrent_bytes = created
        .as_bytes()
        .map_err(|error| format!("Could not serialize the .torrent file: {error:#}"))?
        .to_vec();
    let parsed = librqbit::torrent_from_bytes(&torrent_bytes)
        .map_err(|error| format!("Could not validate the created torrent: {error}"))?;
    created.meta.info_hash = parsed.info_hash;
    Ok(torrent_bytes)
}

fn cleanup_staged_source_error(message: String, staged_source: Option<&Path>) -> String {
    let Some(staged_source) = staged_source else {
        return message;
    };
    match remove_staged_source(staged_source) {
        Ok(()) => message,
        Err(cleanup_error) => format!("{message}; {cleanup_error}"),
    }
}

fn snapshot(share: &ActiveShare) -> ShareSnapshot {
    let stats = share.torrent.stats();
    let peers = share
        .torrent
        .live()
        .map(|live| {
            let mut peers: Vec<_> = live
                .per_peer_stats_snapshot(librqbit::http_api_types::PeerStatsFilter::default())
                .peers
                .into_iter()
                .map(|(address, stats)| PeerSnapshot {
                    address,
                    uploaded_human: format_bytes(stats.counters.uploaded_bytes),
                })
                .collect();
            peers.sort_by(|left, right| left.address.cmp(&right.address));
            peers
        })
        .unwrap_or_default();
    let paused = share.torrent.is_paused();
    let error = stats.error.clone();
    let status_label = if error.is_some() {
        "Error"
    } else if paused {
        "Paused"
    } else if stats.finished {
        "Seeding"
    } else {
        "Checking files"
    };
    ShareSnapshot {
        name: share.name.clone(),
        magnet: share.magnet.clone(),
        peer_port: share.session.announce_port(),
        peers,
        uploaded_bytes: stats.uploaded_bytes,
        uploaded_human: format_bytes(stats.uploaded_bytes),
        total_bytes: stats.total_bytes,
        total_human: format_bytes(stats.total_bytes),
        ratio_percent: ratio_percent(stats.uploaded_bytes, stats.total_bytes),
        check_progress_percent: if stats.total_bytes == 0 {
            0
        } else {
            ((stats.progress_bytes as f64 / stats.total_bytes as f64) * 100.0).clamp(0.0, 100.0)
                as u8
        },
        temporary_copy: share.staged_source.is_some(),
        peer_log_error: share
            .peer_log_error
            .lock()
            .ok()
            .and_then(|error| error.clone()),
        upload_speed: stats
            .live
            .as_ref()
            .map(|live| live.upload_speed.to_string())
            .unwrap_or_else(|| "0 B/s".to_string()),
        paused,
        status_label: status_label.to_string(),
        error,
    }
}

fn append_peer_download_log_entry(path: &Path, entry: &PeerDownloadLogEntry) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("Could not open peer log {}: {error}", path.display()))?;
    serde_json::to_writer(&mut file, entry)
        .map_err(|error| format!("Could not encode peer log entry: {error}"))?;
    file.write_all(b"\n")
        .map_err(|error| format!("Could not write peer log {}: {error}", path.display()))?;
    file.flush()
        .map_err(|error| format!("Could not flush peer log {}: {error}", path.display()))
}

fn start_peer_logger(
    torrent: Arc<ManagedTorrent>,
    log_path: PathBuf,
    torrent_name: String,
    log_error: Arc<std::sync::Mutex<Option<String>>>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut logged_addresses = HashSet::new();
        let mut interval = tokio::time::interval(Duration::from_millis(10));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            let Some(live) = torrent.live() else {
                continue;
            };
            let peer_stats =
                live.per_peer_stats_snapshot(librqbit::http_api_types::PeerStatsFilter::default());
            for (address, stats) in peer_stats.peers {
                let uploaded_bytes = stats.counters.uploaded_bytes;
                if uploaded_bytes == 0 || logged_addresses.contains(&address) {
                    continue;
                }
                let timestamp_unix_ms =
                    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
                        Ok(duration) => duration.as_millis().min(u64::MAX as u128) as u64,
                        Err(error) => {
                            if let Ok(mut log_error) = log_error.lock() {
                                *log_error =
                                    Some(format!("Could not timestamp peer log entry: {error}"));
                            }
                            return;
                        }
                    };
                let entry = PeerDownloadLogEntry {
                    timestamp_unix_ms,
                    address: address.clone(),
                    ip: peer_ip(&address),
                    torrent_name: torrent_name.clone(),
                    uploaded_bytes,
                };
                if let Err(error) = append_peer_download_log_entry(&log_path, &entry) {
                    if let Ok(mut log_error) = log_error.lock() {
                        *log_error = Some(error);
                    }
                    return;
                }
                logged_addresses.insert(address);
            }
        }
    })
}

fn read_peer_download_log(path: &Path) -> Result<PeerDownloadLogSnapshot, String> {
    use std::io::BufRead;

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(PeerDownloadLogSnapshot {
                entries: Vec::new(),
                peers: Vec::new(),
                total_entries: 0,
                path: path.display().to_string(),
            });
        }
        Err(error) => {
            return Err(format!(
                "Could not open peer log {}: {error}",
                path.display()
            ));
        }
    };
    let mut entries = std::collections::VecDeque::with_capacity(100);
    let mut peers = std::collections::HashMap::<String, PeerDownloadPeer>::new();
    let mut total_entries = 0usize;
    for (index, line) in std::io::BufReader::new(file).lines().enumerate() {
        let line =
            line.map_err(|error| format!("Could not read peer log line {}: {error}", index + 1))?;
        let mut entry: PeerDownloadLogEntry = serde_json::from_str(&line)
            .map_err(|error| format!("Could not parse peer log line {}: {error}", index + 1))?;
        if entry.ip.is_empty() {
            entry.ip = peer_ip(&entry.address);
        }
        total_entries = total_entries.saturating_add(1);
        peers
            .entry(entry.ip.clone())
            .and_modify(|peer| {
                peer.record_count = peer.record_count.saturating_add(1);
                peer.uploaded_bytes = peer.uploaded_bytes.saturating_add(entry.uploaded_bytes);
                if entry.timestamp_unix_ms >= peer.last_seen_unix_ms {
                    peer.latest_address.clone_from(&entry.address);
                    peer.last_seen_unix_ms = entry.timestamp_unix_ms;
                }
            })
            .or_insert_with(|| PeerDownloadPeer {
                ip: entry.ip.clone(),
                latest_address: entry.address.clone(),
                record_count: 1,
                uploaded_bytes: entry.uploaded_bytes,
                last_seen_unix_ms: entry.timestamp_unix_ms,
            });
        if entries.len() == 100 {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
    let mut peers: Vec<_> = peers.into_values().collect();
    peers.sort_by(|left, right| {
        right
            .last_seen_unix_ms
            .cmp(&left.last_seen_unix_ms)
            .then_with(|| left.ip.cmp(&right.ip))
    });
    Ok(PeerDownloadLogSnapshot {
        entries: entries.into_iter().rev().collect(),
        peers,
        total_entries,
        path: path.display().to_string(),
    })
}

fn validate_source(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read the selected path: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("Choose a file or folder directly, not a symbolic link.".to_string());
    }
    if !metadata.is_file() && !metadata.is_dir() {
        return Err("Choose a regular file or a folder.".to_string());
    }
    Ok(())
}

fn paths_refer_to_same_file(source: &Path, running_executable: &Path) -> Result<bool, String> {
    let source = std::fs::canonicalize(source)
        .map_err(|error| format!("Could not resolve the selected file: {error}"))?;
    let running_executable = std::fs::canonicalize(running_executable)
        .map_err(|error| format!("Could not resolve the running executable: {error}"))?;
    #[cfg(windows)]
    {
        Ok(source
            .to_string_lossy()
            .eq_ignore_ascii_case(&running_executable.to_string_lossy()))
    }
    #[cfg(not(windows))]
    {
        Ok(source == running_executable)
    }
}

fn source_opens_read_write(path: &Path) -> Result<bool, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Could not inspect {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(true);
    }
    if metadata.is_file() {
        return Ok(std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .is_ok());
    }
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)
            .map_err(|error| format!("Could not read {}: {error}", path.display()))?
        {
            let entry = entry.map_err(|error| format!("Could not read folder entry: {error}"))?;
            if !source_opens_read_write(&entry.path())? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn copy_source_tree(source: &Path, destination: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(source)
        .map_err(|error| format!("Could not inspect {}: {error}", source.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    if metadata.is_file() {
        std::fs::copy(source, destination).map_err(|error| {
            format!(
                "Could not make a temporary copy of {}: {error}",
                source.display()
            )
        })?;
    } else if metadata.is_dir() {
        std::fs::create_dir_all(destination)
            .map_err(|error| format!("Could not create {}: {error}", destination.display()))?;
        for entry in std::fs::read_dir(source)
            .map_err(|error| format!("Could not read {}: {error}", source.display()))?
        {
            let entry = entry.map_err(|error| format!("Could not read folder entry: {error}"))?;
            copy_source_tree(&entry.path(), &destination.join(entry.file_name()))?;
        }
    }
    Ok(())
}

fn make_source_writable(path: &Path) -> Result<(), String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Could not prepare {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(());
    }
    let mut permissions = metadata.permissions();
    #[cfg(windows)]
    permissions.set_readonly(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() | 0o200);
    }
    std::fs::set_permissions(path, permissions)
        .map_err(|error| format!("Could not prepare {}: {error}", path.display()))?;
    if metadata.is_dir() {
        for entry in std::fs::read_dir(path)
            .map_err(|error| format!("Could not read {}: {error}", path.display()))?
        {
            let entry = entry.map_err(|error| format!("Could not read folder entry: {error}"))?;
            make_source_writable(&entry.path())?;
        }
    }
    Ok(())
}

fn stage_source_for_seeding(
    source: &Path,
    running_executable: &Path,
    staging_root: &Path,
) -> Result<Option<PathBuf>, String> {
    if !paths_refer_to_same_file(source, running_executable)? && source_opens_read_write(source)? {
        return Ok(None);
    }
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| format!("Could not create a temporary share copy: {error}"))?
        .as_nanos();
    let staging_dir = staging_root.join(format!("{}-{timestamp}", std::process::id()));
    std::fs::create_dir_all(&staging_dir)
        .map_err(|error| format!("Could not create a temporary share folder: {error}"))?;
    let staged_source = staging_dir.join(
        source
            .file_name()
            .ok_or_else(|| "The selected content has no file name.".to_string())?,
    );
    if let Err(error) =
        copy_source_tree(source, &staged_source).and_then(|()| make_source_writable(&staged_source))
    {
        let _ = remove_staged_source(&staged_source);
        return Err(error);
    }
    Ok(Some(staged_source))
}

fn remove_staged_source(path: &Path) -> Result<(), String> {
    let result = if path.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    match result {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "Could not remove temporary share copy {}: {error}",
                path.display()
            ));
        }
    }
    if let Some(directory) = path.parent() {
        match std::fs::remove_dir(directory) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "Could not remove temporary share folder {}: {error}",
                    directory.display()
                ));
            }
        }
    }
    Ok(())
}

fn source_size(path: &Path) -> Result<u64, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;
    if metadata.file_type().is_symlink() {
        return Ok(0);
    }
    if metadata.is_file() {
        return Ok(metadata.len());
    }
    if !metadata.is_dir() {
        return Ok(0);
    }
    let mut total = 0u64;
    for entry in std::fs::read_dir(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?
    {
        let entry = entry.map_err(|error| format!("Could not read folder entry: {error}"))?;
        total = total
            .checked_add(source_size(&entry.path())?)
            .ok_or_else(|| "The selected content is too large to measure.".to_string())?;
    }
    Ok(total)
}

#[tauri::command]
async fn get_source_info(source_path: String) -> Result<SourceInfo, String> {
    tokio::task::spawn_blocking(move || {
        let path = PathBuf::from(source_path);
        validate_source(&path)?;
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("Selected content")
            .to_string();
        let size_bytes = source_size(&path)?;
        Ok(SourceInfo {
            name,
            size_bytes,
            size_human: format_bytes(size_bytes),
        })
    })
    .await
    .map_err(|error| format!("Could not measure the selected content: {error}"))?
}

#[tauri::command]
async fn parse_tracker_list_command(input: String) -> Result<Vec<String>, String> {
    parse_tracker_list(&input)
}

#[tauri::command]
async fn fetch_tracker_list_command(url: String) -> Result<Vec<String>, String> {
    fetch_tracker_list(&url).await
}

async fn create_metainfo(source:&Path,trackers:Vec<String>,piece_length:u32)
    -> Result<(librqbit::CreateTorrentResult,Vec<u8>,u64),String> {
    let mut created = librqbit::create_torrent(source, CreateTorrentOptions {
        name:None, trackers, piece_length:Some(piece_length)
    }, &librqbit::spawn_utils::BlockingSpawner::new(1)).await
        .map_err(|e|format!("Could not create the torrent: {e:#}"))?;
    let total = source_size(source)?;
    let bytes = serialize_compatible_torrent(&mut created,total)?;
    Ok((created,bytes,total))
}

#[tauri::command]
async fn create_share(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    source_path: String,
    trackers: Vec<String>,
    piece_length: u32,
    peer_limit: usize,
    upload_limit_kib: u32,
    dht_enabled: bool,
    upnp_enabled: bool,
    network_acknowledged: bool,
    bind_ip: Option<Ipv4Addr>,
) -> Result<ShareSnapshot, String> {
    if !network_acknowledged {
        return Err("Confirm the network-visibility notice before starting a share.".to_string());
    }
    let path = PathBuf::from(&source_path);
    validate_source(&path)?;
    if source_size(&path)? == 0 {
        return Err("Choose a non-empty file or folder to create a torrent.".to_string());
    }
    if !ALLOWED_PIECE_LENGTHS.contains(&piece_length) {
        return Err("Choose one of the available torrent piece sizes.".to_string());
    }
    if !(1..=500).contains(&peer_limit) {
        return Err("The peer limit must be between 1 and 500.".to_string());
    }
    if upload_limit_kib > MAX_UPLOAD_LIMIT_KIB {
        return Err(format!(
            "The upload limit must be 0 (unlimited) or at most {MAX_UPLOAD_LIMIT_KIB} KiB/s."
        ));
    }
    let trackers = if trackers.is_empty() {
        Vec::new()
    } else {
        parse_tracker_list(&trackers.join("\n"))?
    };
    if trackers.is_empty() && !dht_enabled {
        return Err(
            "Add at least one tracker or enable DHT so peers can find this share.".to_string(),
        );
    }

    let mut active = state.share.lock().await;
    if active.is_some() {
        return Err("Stop and clear the current share before creating another one.".to_string());
    }
    adapters::validate(bind_ip)?;
    diagnostics::check_source(&path)?;
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Could not locate app data folder: {error}"))?;
    std::fs::create_dir_all(&data_dir)
        .map_err(|error| format!("Could not create app data folder: {error}"))?;
    let peer_log_path = data_dir.join("peer-downloads.jsonl");
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&peer_log_path)
        .map_err(|error| {
            format!(
                "Could not create peer log {}: {error}",
                peer_log_path.display()
            )
        })?;

    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("Shared files")
        .to_string();
    // Windows can allow two wildcard binds. A second listener can then receive
    // handshakes for the wrong torrent, leaving the client waiting for metadata.
    let port = if tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, DEFAULT_PEER_PORT))
        .await
        .is_ok()
        || std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED, DEFAULT_PEER_PORT)).is_err()
    {
        std::net::TcpListener::bind((Ipv4Addr::UNSPECIFIED,0))
            .and_then(|socket|socket.local_addr()).map_err(|e|e.to_string())?.port()
    } else {
        DEFAULT_PEER_PORT
    };
    diagnostics::record(&format!("create_share bind_ip={bind_ip:?} requested_port={port} default_busy={} trackers={} dht={dht_enabled} router_mapping={upnp_enabled} peer_limit={peer_limit} upload_kib={upload_limit_kib} piece_length={piece_length} folder={}",port != DEFAULT_PEER_PORT,trackers.len(),path.is_dir()));
    if !worker::IMAGE.is_empty() {
        let (created, bytes, total) = create_metainfo(&path, trackers, piece_length).await?;
        let magnet = magnet_link(&created);
        let options = serde_json::json!({
            "bind_ip":bind_ip, "port":port, "dht":dht_enabled, "mapping":upnp_enabled,
            "peers":peer_limit, "limit":upload_limit_kib.saturating_mul(1024),
            "name":name, "length":bytes.len(), "parent":path.parent().ok_or("Missing parent directory")?,
            "debug":diagnostics::enabled(), "log":peer_log_path
        });
        let (worker,result) = tokio::task::spawn_blocking(move || -> Result<_,String> {
            let mut worker = worker::Worker::start(&data_dir,options,bytes,name,magnet,total)?;
            let result = worker.status("status")?;
            Ok((worker,result))
        }).await.map_err(|e|e.to_string())??;
        *state.source.lock().unwrap() = path.canonicalize().ok();
        *active = Some(Engine::Libtorrent(worker));
        return Ok(result);
    }
    let running_executable = std::env::current_exe()
        .map_err(|error| format!("Could not locate the running app: {error}"))?;
    let staged_source =
        stage_source_for_seeding(&path, &running_executable, &data_dir.join("staged-shares"))?;
    let source_to_seed = staged_source.as_deref().unwrap_or(&path);
    let mut session_options = SessionOptions::default();
    if !dht_enabled {
        session_options.dht = None;
    }
    session_options.listen = Some(ListenerOptions {
        mode: ListenerMode::TcpAndUtp,
        listen_addr: (Ipv6Addr::UNSPECIFIED, port).into(),
        enable_upnp_port_forwarding: upnp_enabled,
        ..ListenerOptions::default()
    });
    session_options.disable_local_service_discovery = false;
    session_options.peer_limit = Some(peer_limit);
    session_options.ratelimits = LimitsConfig {
        upload_bps: NonZeroU32::new(upload_limit_kib.saturating_mul(1024)),
        ..LimitsConfig::default()
    };
    let session = match Session::new_with_opts(data_dir.join("share-cache"), session_options).await
    {
        Ok(session) => session,
        Err(error) => {
            let message = format!("Could not start the torrent session: {error:#}");
            if let Some(staged_source) = &staged_source {
                return match remove_staged_source(staged_source) {
                    Ok(()) => Err(message),
                    Err(cleanup_error) => Err(format!("{message}; {cleanup_error}")),
                };
            }
            return Err(message);
        }
    };
    let (created, torrent_bytes, _) = match create_metainfo(source_to_seed, trackers, piece_length).await {
        Ok(data) => data,
        Err(error) => {
            session.stop().await;
            return Err(cleanup_staged_source_error(error, staged_source.as_deref()));
        }
    };
    let added = session
        .add_torrent(
            AddTorrent::TorrentFileBytes(torrent_bytes.clone().into()),
            Some(AddTorrentOptions {
                paused: false,
                overwrite: true,
                output_folder: Some(created.output_folder.to_string_lossy().into_owned()),
                ..AddTorrentOptions::default()
            }),
        )
        .await;
    let torrent = match added {
        Ok(response) => match response.into_handle() {
            Some(torrent) => torrent,
            None => {
                session.stop().await;
                let message = "The torrent was added without a seeding handle.".to_string();
                return Err(cleanup_staged_source_error(
                    message,
                    staged_source.as_deref(),
                ));
            }
        },
        Err(error) => {
            session.stop().await;
            let message = format!("Could not create or start the torrent: {error:#}");
            return Err(cleanup_staged_source_error(
                message,
                staged_source.as_deref(),
            ));
        }
    };
    let magnet = magnet_link(&created);
    let peer_log_error = Arc::new(std::sync::Mutex::new(None));
    let peer_log_task = start_peer_logger(
        Arc::clone(&torrent),
        peer_log_path.clone(),
        name.clone(),
        Arc::clone(&peer_log_error),
    );
    let share = ActiveShare {
        session,
        torrent,
        magnet,
        torrent_bytes: Arc::new(torrent_bytes),
        peer_log_error,
        peer_log_task,
        name,
        staged_source,
    };
    let result = snapshot(&share);
    diagnostics::snapshot(&result);
    *state.source.lock().unwrap() = path.canonicalize().ok();
    *active = Some(Engine::Native(share));
    Ok(result)
}

#[tauri::command]
async fn get_peer_download_log(app: tauri::AppHandle) -> Result<PeerDownloadLogSnapshot, String> {
    let path = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Could not locate app data folder: {error}"))?
        .join("peer-downloads.jsonl");
    tokio::task::spawn_blocking(move || read_peer_download_log(&path))
        .await
        .map_err(|error| format!("Could not load peer log: {error}"))?
}

#[tauri::command]
async fn save_torrent_file(state: State<'_, AppState>, output_path: String) -> Result<(), String> {
    let active = state.share.lock().await;
    let torrent_bytes = active
        .as_ref()
        .map(|share| match share { Engine::Native(s)=>Arc::clone(&s.torrent_bytes),Engine::Libtorrent(w)=>Arc::clone(&w.bytes) })
        .ok_or_else(|| "There is no active share to save.".to_string())?;
    drop(active);

    diagnostics::record(&format!("torrent export requested bytes={}",torrent_bytes.len()));
    let path = PathBuf::from(output_path);
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"))
    {
        return Err("Choose a file name ending in .torrent.".to_string());
    }
    tokio::task::spawn_blocking(move || {
        write_torrent_file(&path, torrent_bytes.as_slice())
            .map_err(|error| format!("Could not save {}: {error}", path.display()))
    })
    .await
    .map_err(|error| format!("Could not save the .torrent file: {error}"))?
    .inspect(|_| diagnostics::record("torrent export succeeded"))
    .inspect_err(|_| diagnostics::record("torrent export failed"))
}

fn write_torrent_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(error) = file.write_all(bytes) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

#[tauri::command]
async fn get_share_status(state: State<'_, AppState>) -> Result<ShareSnapshot, String> {
    let mut active = state.share.lock().await;
    let share = match active.as_mut().ok_or("There is no active share.")? {
        Engine::Native(s)=>s,
        Engine::Libtorrent(w)=>return w.status("status"),
    };
    let status = snapshot(share);
    diagnostics::snapshot(&status);
    Ok(status)
}

#[tauri::command]
async fn toggle_seeding(state: State<'_, AppState>) -> Result<ShareSnapshot, String> {
    let mut active = state.share.lock().await;
    let share = match active.as_mut().ok_or("There is no active share.")? {
        Engine::Native(s)=>s,
        Engine::Libtorrent(w)=>return w.status("toggle"),
    };
    if share.torrent.is_paused() {
        share
            .session
            .unpause(&share.torrent)
            .await
            .map_err(|error| format!("Could not resume seeding: {error:#}"))?;
    } else {
        share
            .session
            .pause(&share.torrent)
            .await
            .map_err(|error| format!("Could not stop seeding: {error:#}"))?;
    }
    let status = snapshot(share);
    diagnostics::snapshot(&status);
    Ok(status)
}

#[tauri::command]
async fn clear_share(state: State<'_, AppState>) -> Result<Option<String>, String> {
    let mut active = state.share.lock().await;
    let Some(engine) = active.take() else {
        return Ok(None);
    };
    diagnostics::record("clear_share");
    *state.source.lock().unwrap() = None;
    let mut share = match engine {
        Engine::Native(s)=>s,
        Engine::Libtorrent(w)=>{
            tokio::task::spawn_blocking(move||drop(w)).await.map_err(|e|e.to_string())?;
            return Ok(None)
        }
    };
    share.session.stop().await;
    if let Some(staged_source) = &share.staged_source {
        if let Err(error) = remove_staged_source(staged_source) {
            return Ok(Some(error));
        }
        share.staged_source = None;
    }
    Ok(None)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState::default())
        .manage(worker::Receiver::default())
        .invoke_handler(tauri::generate_handler![
            worker::receive_command,
            adapters::network_adapters,
            diagnostics::set_debug_mode,
            parse_tracker_list_command,
            fetch_tracker_list_command,
            get_source_info,
            create_share,
            get_peer_download_log,
            save_torrent_file,
            get_share_status,
            toggle_seeding,
            clear_share
        ])
        .run(tauri::generate_context!())
        .expect("error while running Torrent Share");
}

#[cfg(test)]
mod tests {
    use super::{
        PeerDownloadLogEntry, append_peer_download_log_entry, format_bytes, is_public_ip,
        magnet_link, parse_tracker_list, paths_refer_to_same_file, peer_ip, ratio_percent,
        read_peer_download_log, remove_staged_source, serialize_compatible_torrent, source_size,
        stage_source_for_seeding, write_torrent_file,
    };
    use std::{
        fs,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn torrent_export_preserves_an_existing_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("torrent-share-export-{unique}.torrent"));
        write_torrent_file(&path, b"original").unwrap();
        let error = write_torrent_file(&path, b"replacement").unwrap_err();
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(bytes, b"original");
    }

    #[test]
    fn tracker_lists_trim_comments_and_deduplicate() {
        let parsed = parse_tracker_list(
            "# comment\n\n https://tracker.example/announce \nhttps://tracker.example/announce\nudp://tracker.example:6969",
        )
        .expect("valid tracker list");
        assert_eq!(
            parsed,
            [
                "https://tracker.example/announce",
                "udp://tracker.example:6969"
            ]
        );
    }

    #[test]
    fn tracker_lists_reject_unsupported_schemes_and_credentials() {
        assert!(parse_tracker_list("file:///private/data").is_err());
        assert!(parse_tracker_list("https://user:pass@tracker.example/announce").is_err());
    }

    #[test]
    fn byte_formatting_uses_decimal_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1_500), "1.50 KB");
        assert_eq!(format_bytes(2_000_000_000), "2.00 GB");
    }

    #[tokio::test]
    async fn magnet_preserves_the_metainfo_hash_and_tracker_query_parameters() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "torrent-share-metainfo-test-{}-{unique}.bin",
            std::process::id()
        ));
        fs::write(&path, b"torrent metainfo").expect("write source file");

        let trackers = vec![
            "https://tracker.example/announce?key=a+b&token=%23".to_string(),
            "udp://tracker.example:6969/announce".to_string(),
        ];
        let mut created = librqbit::create_torrent(
            &path,
            librqbit::CreateTorrentOptions {
                trackers: trackers.clone(),
                ..Default::default()
            },
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .expect("create torrent");
        let bytes = serialize_compatible_torrent(&mut created, b"torrent metainfo".len() as u64)
            .expect("serialize torrent file");
        let decoded = librqbit::torrent_from_bytes(&bytes).expect("parse torrent file");
        let magnet = librqbit::Magnet::parse(&magnet_link(&created)).expect("parse magnet");
        assert_eq!(magnet.as_id20(), Some(decoded.info_hash));
        assert_eq!(magnet.trackers, trackers);
        fs::remove_file(path).expect("remove source file");
    }

    #[tokio::test]
    async fn exact_piece_multiple_has_valid_hash_count_and_info_hash() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "torrent-share-exact-piece-test-{}-{unique}.bin",
            std::process::id()
        ));
        let piece_length = 16 * 1024;
        let total_bytes = u64::from(piece_length) * 2;
        fs::write(&path, vec![0x5a; total_bytes as usize]).expect("write source file");

        let mut created = librqbit::create_torrent(
            &path,
            librqbit::CreateTorrentOptions {
                name: None,
                trackers: Vec::new(),
                piece_length: Some(piece_length),
            },
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .expect("create torrent");
        let expected_hash_bytes = 2 * 20;
        assert_eq!(
            created.meta.info.data.pieces.as_ref().len(),
            expected_hash_bytes + 20,
            "the locked librqbit version reproduces its exact-multiple bug"
        );

        let bytes = serialize_compatible_torrent(&mut created, total_bytes)
            .expect("serialize standards-compliant torrent");
        let decoded = librqbit::torrent_from_bytes(&bytes).expect("parse torrent file");
        assert_eq!(decoded.info.data.pieces.as_ref().len(), expected_hash_bytes);
        assert_eq!(decoded.info_hash, created.info_hash());
        fs::remove_file(path).expect("remove source file");
    }

    #[test]
    fn upload_ratio_is_relative_to_content_size() {
        assert_eq!(ratio_percent(4_000_000_000, 2_000_000_000), 200.0);
        assert_eq!(ratio_percent(1_000_000_000, 2_000_000_000), 50.0);
        assert_eq!(ratio_percent(12, 0), 0.0);
    }

    #[test]
    fn peer_log_reads_recent_records_and_preserves_total_count() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "torrent-share-peer-log-test-{}-{unique}.jsonl",
            std::process::id()
        ));
        for index in 0..105 {
            let address = match index % 3 {
                0 => format!("192.0.2.1:{}", 6881 + index),
                1 => "203.0.113.8:6881".to_string(),
                _ => "[2001:db8::1]:6881".to_string(),
            };
            let entry = PeerDownloadLogEntry {
                timestamp_unix_ms: index,
                ip: peer_ip(&address),
                address,
                torrent_name: "test file".to_string(),
                uploaded_bytes: index,
            };
            append_peer_download_log_entry(&path, &entry).expect("append test entry");
        }
        let log = read_peer_download_log(&path).expect("read peer log");
        assert_eq!(log.total_entries, 105);
        assert_eq!(log.entries.len(), 100);
        assert_eq!(log.entries[0].timestamp_unix_ms, 104);
        assert_eq!(log.entries[99].timestamp_unix_ms, 5);
        assert_eq!(log.peers.len(), 3);
        assert_eq!(log.peers[0].ip, "2001:db8::1");
        assert_eq!(log.peers[0].record_count, 35);
        assert_eq!(log.peers[0].last_seen_unix_ms, 104);
        assert_eq!(log.peers[1].ip, "203.0.113.8");
        assert_eq!(log.peers[2].ip, "192.0.2.1");

        fs::remove_file(path).expect("remove test log");
    }

    #[test]
    fn peer_log_groups_legacy_records_by_ip_without_port() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "torrent-share-peer-log-legacy-test-{}-{unique}.jsonl",
            std::process::id()
        ));
        fs::write(
            &path,
            "{\"timestamp_unix_ms\":1,\"address\":\"192.0.2.9:6881\",\"torrent_name\":\"first\",\"uploaded_bytes\":10}\n\
             {\"timestamp_unix_ms\":2,\"address\":\"192.0.2.9:51234\",\"torrent_name\":\"second\",\"uploaded_bytes\":20}\n",
        )
        .expect("write legacy entries");

        let log = read_peer_download_log(&path).expect("read legacy peer log");
        assert_eq!(log.peers.len(), 1);
        assert_eq!(log.peers[0].ip, "192.0.2.9");
        assert_eq!(log.peers[0].record_count, 2);
        assert_eq!(log.peers[0].uploaded_bytes, 30);
        assert_eq!(log.peers[0].latest_address, "192.0.2.9:51234");

        fs::remove_file(path).expect("remove legacy test log");
    }

    #[test]
    fn read_only_sources_are_copied_for_seeding() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "torrent-share-read-only-test-{}-{unique}.bin",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create test folder");
        let source = root.join("read-only.bin");
        let executable = root.join("other.exe");
        fs::write(&source, b"seed data").expect("write test file");
        fs::write(&executable, b"not the running executable").expect("write test executable");
        let mut permissions = fs::metadata(&source)
            .expect("read permissions")
            .permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&source, permissions).expect("mark source read-only");

        let staging_root = root.join("staging");
        let staged = stage_source_for_seeding(&source, &executable, &staging_root)
            .expect("stage read-only source")
            .expect("read-only source should be staged");
        assert_eq!(fs::read(&staged).expect("read staged file"), b"seed data");
        assert_eq!(fs::read(&source).expect("read original file"), b"seed data");

        remove_staged_source(&staged).expect("remove staged file");
        fs::remove_file(source).expect("remove test file");
        fs::remove_file(executable).expect("remove test executable");
        fs::remove_dir(staging_root).expect("remove staging root");
        fs::remove_dir(root).expect("remove test folder");
    }

    #[test]
    fn folders_with_read_only_files_are_copied_for_seeding() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "torrent-share-read-only-folder-test-{}-{unique}",
            std::process::id()
        ));
        let source = root.join("source");
        let executable = root.join("other.exe");
        fs::create_dir_all(source.join("nested")).expect("create source folder");
        fs::write(source.join("nested").join("payload.bin"), b"seed data")
            .expect("write test file");
        fs::write(&executable, b"not the running executable").expect("write test executable");
        let file = source.join("nested").join("payload.bin");
        let mut permissions = fs::metadata(&file).expect("read permissions").permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions).expect("mark source read-only");

        let staging_root = root.join("staging");
        let staged = stage_source_for_seeding(&source, &executable, &staging_root)
            .expect("stage read-only folder")
            .expect("folder containing read-only file should be staged");
        assert_eq!(
            fs::read(staged.join("nested").join("payload.bin")).expect("read staged file"),
            b"seed data"
        );
        assert_eq!(fs::read(file).expect("read original file"), b"seed data");

        remove_staged_source(&staged).expect("remove staged folder");
        fs::remove_file(executable).expect("remove test executable");
        fs::remove_dir(staging_root).expect("remove staging root");
        fs::remove_file(source.join("nested").join("payload.bin")).expect("remove source file");
        fs::remove_dir(source.join("nested")).expect("remove nested source folder");
        fs::remove_dir(source).expect("remove source folder");
        fs::remove_dir(root).expect("remove test root");
    }

    #[test]
    fn selected_folder_size_sums_nested_files() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "torrent-share-size-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(folder.join("nested")).expect("create test folder");
        fs::write(folder.join("first.bin"), [1, 2, 3]).expect("write first file");
        fs::write(folder.join("nested").join("second.bin"), [4, 5]).expect("write nested file");

        assert_eq!(source_size(&folder).expect("measure folder"), 5);

        fs::remove_file(folder.join("first.bin")).expect("remove first test file");
        fs::remove_file(folder.join("nested").join("second.bin")).expect("remove nested test file");
        fs::remove_dir(folder.join("nested")).expect("remove nested test folder");
        fs::remove_dir(folder).expect("remove test folder");
    }

    #[test]
    fn running_executable_is_staged_with_original_name_and_content() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "torrent-share-stage-test-{}-{unique}",
            std::process::id()
        ));
        let staging_root = root.join("staging");
        fs::create_dir_all(&root).expect("create test folder");
        let executable = root.join("Torrent-Share.exe");
        fs::write(&executable, b"running executable bytes").expect("write test executable");

        assert!(paths_refer_to_same_file(&executable, &executable).expect("compare paths"));
        let staged = stage_source_for_seeding(&executable, &executable, &staging_root)
            .expect("stage executable")
            .expect("running executable must be staged");
        assert_eq!(
            staged.file_name(),
            executable.file_name(),
            "torrent keeps the original executable name"
        );
        assert_ne!(staged, executable);
        assert_eq!(
            fs::read(&staged).expect("read staged copy"),
            fs::read(&executable).expect("read original")
        );
        assert!(executable.exists());
        remove_staged_source(&staged).expect("remove staged copy");
        assert!(!staged.exists());
        fs::remove_dir(staging_root).expect("remove staging root");
        fs::remove_file(executable).expect("remove test executable");
        fs::remove_dir(root).expect("remove test folder");
    }

    #[test]
    fn ordinary_files_are_not_staged() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "torrent-share-no-stage-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create test folder");
        let source = root.join("document.txt");
        let executable = root.join("torrent-share.exe");
        fs::write(&source, b"ordinary file").expect("write source");
        fs::write(&executable, b"not the selected file").expect("write executable");

        assert!(!paths_refer_to_same_file(&source, &executable).expect("compare paths"));
        assert!(
            stage_source_for_seeding(&source, &executable, &root.join("staging"))
                .expect("check staging")
                .is_none()
        );

        fs::remove_file(source).expect("remove source");
        fs::remove_file(executable).expect("remove executable");
        fs::remove_dir(root).expect("remove test folder");
    }

    #[test]
    fn tracker_list_hosts_must_be_public() {
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!is_public_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2))));
        assert!(is_public_ip(IpAddr::V6(
            "2001:4860:4860::8888".parse().unwrap()
        )));
        assert!(!is_public_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }
}

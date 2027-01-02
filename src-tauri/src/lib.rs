use std::{
    collections::HashSet,
    fs::OpenOptions,
    io::{Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use librqbit::{
    AddTorrent, AddTorrentOptions, CreateTorrentOptions, ListenerOptions, ManagedTorrent, Session,
    SessionOptions, limits::LimitsConfig,
};
use serde::Serialize;
use tauri::{Manager, State};
use tracing_subscriber::fmt::MakeWriter;
use url::Url;

const DEFAULT_PEER_PORT: u16 = 6881;
const MAX_TRACKER_LIST_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRACKERS: usize = 200;
const MAX_RECEIVING_LOG_READ_BYTES: u64 = 64 * 1024;
const MAX_UPLOAD_LIMIT_KIB: u32 = 100_000;
const ALLOWED_PIECE_LENGTHS: [u32; 4] = [262_144, 1_048_576, 4_194_304, 16_777_216];

#[derive(Default)]
struct AppState {
    share: tokio::sync::Mutex<Option<ActiveShare>>,
    receiving: tokio::sync::Mutex<Option<ActiveReceive>>,
    debug_log: Arc<DebugLog>,
}

#[derive(Default)]
struct DebugLog {
    state: Mutex<DebugLogState>,
}

#[derive(Default)]
struct DebugLogState {
    enabled: bool,
    file: Option<std::fs::File>,
    path: Option<PathBuf>,
    tracing_setup_error: Option<String>,
    last_error: Option<String>,
}

struct DebugLogMakeWriter(Arc<DebugLog>);

struct DebugLogEventWriter {
    logger: Arc<DebugLog>,
    event: Vec<u8>,
}

impl DebugLog {
    fn set_enabled(
        &self,
        enabled: bool,
        preferred_directory: &Path,
        fallback_directory: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| "The debug log is unavailable because its lock failed.".to_string())?;
        if !enabled {
            let write_result = if state.enabled {
                write_debug_log_locked(&mut state, b"--- Debug mode disabled ---\n")
            } else {
                Ok(())
            };
            state.enabled = false;
            state.file = None;
            write_result?;
            return Ok(state.path.clone());
        }
        if state.enabled {
            return Ok(state.path.clone());
        }

        let (path, file) = match open_debug_log(preferred_directory).or_else(|preferred_error| {
                open_debug_log(fallback_directory).map_err(|fallback_error| {
                    format!(
                        "Could not create log.txt beside the app ({preferred_error}) or on the Desktop ({fallback_error})."
                    )
                })
            }) {
            Ok(opened) => opened,
            Err(error) => {
                state.last_error = Some(error.clone());
                return Err(error);
            }
        };
        state.path = Some(path.clone());
        state.file = Some(file);
        state.enabled = true;
        state.last_error = None;
        let setup_result = (|| {
            write_debug_log_locked(
                &mut state,
                format!("\n\n--- Debug mode enabled: {} ---\n", timestamp_for_log()).as_bytes(),
            )?;
            if let Some(error) = state.tracing_setup_error.clone() {
                write_debug_log_locked(
                    &mut state,
                    format!("WARNING: tracing subscriber setup failed: {error}\n").as_bytes(),
                )?;
            }
            write_debug_log_locked(
                &mut state,
                format!("Log file: {}\n", path.display()).as_bytes(),
            )
        })();
        if let Err(error) = setup_result {
            state.enabled = false;
            state.file = None;
            state.last_error = Some(error.clone());
            return Err(error);
        }
        Ok(Some(path))
    }

    fn status(&self) -> Result<(bool, Option<PathBuf>, Option<String>), String> {
        let state = self
            .state
            .lock()
            .map_err(|_| "The debug log is unavailable because its lock failed.".to_string())?;
        Ok((state.enabled, state.path.clone(), state.last_error.clone()))
    }

    fn set_error(&self, error: String) {
        if let Ok(mut state) = self.state.lock() {
            state.last_error = Some(error);
        }
    }

    fn set_tracing_setup_error(&self, error: Option<String>) {
        if let Ok(mut state) = self.state.lock() {
            state.tracing_setup_error = error;
        }
    }

    fn write_event(&self, event: &[u8]) -> std::io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| std::io::Error::other("debug log lock is poisoned"))?;
        if state.enabled {
            write_debug_log_locked(&mut state, event).map_err(std::io::Error::other)?;
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct DebugModeSnapshot {
    enabled: bool,
    log_path: Option<String>,
    error: Option<String>,
}

fn debug_mode_config_path(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|directory| directory.join("debug-mode.txt"))
        .map_err(|error| format!("Could not locate app data folder: {error}"))
}

fn read_debug_mode(path: &Path) -> Result<bool, String> {
    match std::fs::read_to_string(path) {
        Ok(value) => match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(format!(
                "Debug mode setting in {} is invalid.",
                path.display()
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "Could not read debug mode setting {}: {error}",
            path.display()
        )),
    }
}

fn initialize_debug_mode_preference(
    path: &Path,
    legacy_enabled: bool,
) -> Result<(bool, bool), String> {
    match std::fs::read_to_string(path) {
        Ok(value) => match value.trim() {
            "true" => Ok((true, false)),
            "false" => Ok((false, false)),
            _ => Err(format!(
                "Debug mode setting in {} is invalid.",
                path.display()
            )),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            persist_debug_mode(path, legacy_enabled)?;
            Ok((legacy_enabled, true))
        }
        Err(error) => Err(format!(
            "Could not read debug mode setting {}: {error}",
            path.display()
        )),
    }
}

fn persist_debug_mode(path: &Path, enabled: bool) -> Result<(), String> {
    let directory = path.parent().ok_or_else(|| {
        "Could not locate app data folder for the debug mode setting.".to_string()
    })?;
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("Could not create app data folder: {error}"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|error| {
            format!(
                "Could not write debug mode setting {}: {error}",
                path.display()
            )
        })?;
    file.write_all(if enabled { b"true\n" } else { b"false\n" })
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            format!(
                "Could not save debug mode setting {}: {error}",
                path.display()
            )
        })
}

fn debug_log_directories(app: &tauri::AppHandle) -> Result<(PathBuf, PathBuf), String> {
    let executable = std::env::current_exe()
        .map_err(|error| format!("Could not locate the app executable: {error}"))?;
    let executable_directory = executable
        .parent()
        .ok_or_else(|| "Could not locate the app executable folder.".to_string())?
        .to_path_buf();
    let desktop_directory = app.path().desktop_dir().ok();

    #[cfg(feature = "portable")]
    let directories = (
        executable_directory.clone(),
        desktop_directory.unwrap_or(executable_directory),
    );
    #[cfg(not(feature = "portable"))]
    let directories = (
        desktop_directory.unwrap_or(executable_directory.clone()),
        executable_directory,
    );

    Ok(directories)
}

fn open_debug_log(directory: &Path) -> Result<(PathBuf, std::fs::File), String> {
    let path = directory.join("log.txt");
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok((path, file))
}

fn write_debug_log_locked(state: &mut DebugLogState, bytes: &[u8]) -> Result<(), String> {
    let path = state
        .path
        .as_deref()
        .map_or_else(|| "log.txt".to_string(), |path| path.display().to_string());
    let Some(file) = state.file.as_mut() else {
        return Ok(());
    };
    file.write_all(bytes)
        .and_then(|()| file.flush())
        .map_err(|error| format!("Could not write debug log {path}: {error}"))
}

fn timestamp_for_log() -> String {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(now) => format!("unix_ms={}", now.as_millis()),
        Err(_) => "unix_ms=unavailable".to_string(),
    }
}

impl<'a> MakeWriter<'a> for DebugLogMakeWriter {
    type Writer = DebugLogEventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        DebugLogEventWriter {
            logger: Arc::clone(&self.0),
            event: Vec::new(),
        }
    }
}

impl Write for DebugLogEventWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.event.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for DebugLogEventWriter {
    fn drop(&mut self) {
        if let Err(error) = self.logger.write_event(&self.event) {
            eprintln!("Torrent Share debug log write failed: {error}");
        }
    }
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

struct ActiveReceive {
    session: Arc<Session>,
    torrent: Arc<ManagedTorrent>,
    log_path: PathBuf,
    last_logged_at: Instant,
    last_logged_state: String,
    log_error: Option<String>,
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
struct ReceivingSnapshot {
    name: String,
    info_hash: String,
    output_folder: String,
    log_path: String,
    status_label: String,
    total_bytes: u64,
    total_human: String,
    downloaded_bytes: u64,
    downloaded_human: String,
    progress_percent: f64,
    download_speed: String,
    connected_peers: u32,
    connecting_peers: u32,
    error: Option<String>,
    log_error: Option<String>,
}

#[derive(Serialize)]
struct ReceivingLogSnapshot {
    path: String,
    entries: Vec<String>,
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
    tracing::info!(tracker_list_url = %url, "Fetching tracker list");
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
        tracing::warn!(tracker_list_host = %host, ?addresses, "Tracker-list host resolved to non-public IPs");
        return Err("The tracker-list host must resolve only to public IP addresses.".to_string());
    }
    tracing::debug!(tracker_list_host = %host, ?addresses, "Resolved tracker-list host");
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
        tracing::warn!(status = %response.status(), "Tracker-list server returned an error");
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
    let trackers = parse_tracker_list(&text)?;
    tracing::info!(
        tracker_count = trackers.len(),
        "Fetched and parsed tracker list"
    );
    Ok(trackers)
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

fn magnet_link(mut magnet: librqbit::Magnet, compact: bool) -> String {
    if compact {
        magnet.trackers.clear();
    }
    magnet.to_string()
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
        total_bytes / piece_length + u64::from(!total_bytes.is_multiple_of(piece_length));
    let expected_hash_bytes = expected_piece_count
        .checked_mul(20)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or_else(|| "The torrent has too many pieces to serialize.".to_string())?;
    let pieces = created.meta.info.data.pieces.as_ref();
    tracing::debug!(
        total_bytes,
        piece_length,
        expected_piece_count,
        actual_piece_count = pieces.len() / 20,
        "Validating torrent piece hashes"
    );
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
        tracing::warn!(
            extra_piece_hashes = (pieces.len() - expected_hash_bytes) / 20,
            "Removing invalid extra piece hashes produced by the torrent engine"
        );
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
    tracing::info!(
        info_hash = ?created.info_hash(),
        torrent_bytes = torrent_bytes.len(),
        total_bytes,
        expected_piece_count,
        "Created and validated torrent metadata"
    );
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
    tracing::trace!(
        torrent = %share.name,
        status = status_label,
        paused,
        total_bytes = stats.total_bytes,
        checked_bytes = stats.progress_bytes,
        uploaded_bytes = stats.uploaded_bytes,
        upload_speed = ?stats.live.as_ref().map(|live| live.upload_speed.to_string()),
        peer_count = peers.len(),
        peer_addresses = ?peers.iter().map(|peer| peer.address.as_str()).collect::<Vec<_>>(),
        error = ?error,
        "Torrent status snapshot"
    );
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

fn append_receiving_log(path: &Path, message: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("Could not open receiving log {}: {error}", path.display()))?;
    writeln!(file, "{} {message}", timestamp_for_log())
        .map_err(|error| format!("Could not write receiving log {}: {error}", path.display()))
}

fn validate_magnet_link(magnet: &str) -> Result<(), String> {
    if magnet.len() > 64 * 1024 {
        return Err("The magnet link is too long.".to_string());
    }
    let parsed =
        Url::parse(magnet.trim()).map_err(|error| format!("Invalid magnet link: {error}"))?;
    if parsed.scheme() != "magnet" {
        return Err("Paste a magnet link starting with magnet:?xt=urn:btih:.".to_string());
    }
    if !parsed
        .query_pairs()
        .any(|(key, value)| key == "xt" && value.to_ascii_lowercase().starts_with("urn:btih:"))
    {
        return Err(
            "The magnet link does not contain a supported BitTorrent info hash.".to_string(),
        );
    }
    Ok(())
}

fn receiving_snapshot(receiving: &mut ActiveReceive) -> ReceivingSnapshot {
    let stats = receiving.torrent.stats();
    let (connected_peers, connecting_peers, download_speed) = stats
        .live
        .as_ref()
        .map(|live| {
            (
                live.snapshot.peer_stats.live,
                live.snapshot.peer_stats.connecting,
                live.download_speed.to_string(),
            )
        })
        .unwrap_or((0, 0, "0 B/s".to_string()));
    let error = stats.error.clone();
    let status_label = if error.is_some() {
        "Error"
    } else if stats.total_bytes == 0 {
        "Requesting metadata"
    } else if stats.finished {
        "Complete"
    } else if connected_peers > 0 && stats.progress_bytes == 0 {
        "Peer connected; waiting for data"
    } else if connected_peers > 0 {
        "Downloading"
    } else if connecting_peers > 0 {
        "Connecting to peers"
    } else {
        "Finding peers"
    };
    let info_hash = format!("{:?}", receiving.torrent.info_hash());
    let name = receiving
        .torrent
        .name()
        .unwrap_or_else(|| "Waiting for torrent metadata".to_string());
    let signature = format!(
        "status={status_label} total_bytes={} downloaded_bytes={} connected_peers={connected_peers} connecting_peers={connecting_peers} error={:?}",
        stats.total_bytes, stats.progress_bytes, error
    );
    if signature != receiving.last_logged_state
        || receiving.last_logged_at.elapsed() >= Duration::from_secs(10)
    {
        let message = format!(
            "receive status info_hash={info_hash} name={name:?} {signature} download_speed={download_speed:?}"
        );
        if let Err(log_error) = append_receiving_log(&receiving.log_path, &message) {
            tracing::error!(error = %log_error, "Could not append receive status to diagnostics log");
            receiving.log_error = Some(log_error);
        } else {
            receiving.log_error = None;
        }
        tracing::trace!(
            info_hash,
            status = status_label,
            total_bytes = stats.total_bytes,
            downloaded_bytes = stats.progress_bytes,
            connected_peers,
            connecting_peers,
            download_speed,
            error = ?error,
            "Receiving status snapshot"
        );
        receiving.last_logged_state = signature;
        receiving.last_logged_at = Instant::now();
    }

    ReceivingSnapshot {
        name,
        info_hash,
        output_folder: receiving.torrent.output_folder().display().to_string(),
        log_path: receiving.log_path.display().to_string(),
        status_label: status_label.to_string(),
        total_bytes: stats.total_bytes,
        total_human: format_bytes(stats.total_bytes),
        downloaded_bytes: stats.progress_bytes,
        downloaded_human: format_bytes(stats.progress_bytes),
        progress_percent: if stats.total_bytes == 0 {
            0.0
        } else {
            (stats.progress_bytes as f64 / stats.total_bytes as f64 * 100.0).clamp(0.0, 100.0)
        },
        download_speed,
        connected_peers,
        connecting_peers,
        error,
        log_error: receiving.log_error.clone(),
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
                tracing::info!(
                    peer_address = %address,
                    peer_uploaded_bytes = uploaded_bytes,
                    torrent = %torrent_name,
                    "Peer upload observed and added to the local history log"
                );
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
    compact_magnet: bool,
    network_acknowledged: bool,
) -> Result<ShareSnapshot, String> {
    tracing::info!(
        source_path = %source_path,
        piece_length,
        peer_limit,
        upload_limit_kib,
        dht_enabled,
        upnp_enabled,
        compact_magnet,
        trackers = ?trackers,
        network_acknowledged,
        "Starting torrent creation"
    );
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
    if compact_magnet && !dht_enabled {
        return Err(
            "A short magnet link needs DHT enabled because it omits tracker addresses.".to_string(),
        );
    }

    let mut active = state.share.lock().await;
    if active.is_some() {
        return Err("Stop and clear the current share before creating another one.".to_string());
    }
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
    let running_executable = std::env::current_exe()
        .map_err(|error| format!("Could not locate the running app: {error}"))?;
    let staged_source =
        stage_source_for_seeding(&path, &running_executable, &data_dir.join("staged-shares"))?;
    let source_to_seed = staged_source.as_deref().unwrap_or(&path);
    tracing::info!(
        source_to_seed = %source_to_seed.display(),
        temporary_copy = staged_source.is_some(),
        content_bytes = source_size(source_to_seed).unwrap_or_default(),
        "Preparing torrent session"
    );
    let mut session_options = SessionOptions::default();
    if !dht_enabled {
        session_options.dht = None;
    }
    session_options.listen = Some(ListenerOptions {
        listen_addr: (Ipv6Addr::UNSPECIFIED, DEFAULT_PEER_PORT).into(),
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
    tracing::info!(
        listen_port = ?session.announce_port(),
        dht_enabled,
        upnp_enabled,
        peer_limit,
        upload_limit_kib,
        "Torrent session started"
    );
    let mut created = match librqbit::create_torrent(
        source_to_seed,
        CreateTorrentOptions {
            name: None,
            trackers,
            piece_length: Some(piece_length),
        },
        &librqbit::spawn_utils::BlockingSpawner::new(1),
    )
    .await
    {
        Ok(created) => created,
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "Torrent metadata creation failed");
            session.stop().await;
            let error = format!("Could not create or start the torrent: {error:#}");
            return Err(cleanup_staged_source_error(error, staged_source.as_deref()));
        }
    };
    let total_bytes = match source_size(source_to_seed) {
        Ok(total_bytes) => total_bytes,
        Err(error) => {
            session.stop().await;
            let message = format!("Could not measure the content for its torrent: {error}");
            return Err(cleanup_staged_source_error(
                message,
                staged_source.as_deref(),
            ));
        }
    };
    let torrent_bytes = match serialize_compatible_torrent(&mut created, total_bytes) {
        Ok(bytes) => bytes,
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
            tracing::error!(error = %format!("{error:#}"), "Could not add torrent to session");
            session.stop().await;
            let message = format!("Could not create or start the torrent: {error:#}");
            return Err(cleanup_staged_source_error(
                message,
                staged_source.as_deref(),
            ));
        }
    };
    let magnet = magnet_link(created.as_magnet(), compact_magnet);
    tracing::info!(
        magnet = %magnet,
        torrent_bytes = torrent_bytes.len(),
        listen_port = ?session.announce_port(),
        "Torrent is serving and magnet link is ready"
    );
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
    *active = Some(share);
    Ok(result)
}

#[tauri::command]
async fn start_receiving(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    magnet: String,
    output_folder: String,
    network_acknowledged: bool,
) -> Result<ReceivingSnapshot, String> {
    if !network_acknowledged {
        return Err("Confirm the network-visibility notice before receiving.".to_string());
    }
    let magnet = magnet.trim().to_string();
    validate_magnet_link(&magnet)?;

    let mut receiving = state.receiving.lock().await;
    if receiving.is_some() {
        return Err("Stop the current receive before starting another.".to_string());
    }

    let output_folder = PathBuf::from(output_folder);
    std::fs::create_dir_all(&output_folder)
        .map_err(|error| format!("Could not create download folder: {error}"))?;
    if !output_folder.is_dir() {
        return Err("Choose an existing folder for received files.".to_string());
    }
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Could not locate app data folder: {error}"))?;
    std::fs::create_dir_all(&data_dir)
        .map_err(|error| format!("Could not create app data folder: {error}"))?;
    let log_path = data_dir.join("receiving-log.txt");
    append_receiving_log(
        &log_path,
        &format!(
            "receive started output_folder={:?} magnet_length={} dht_enabled=true",
            output_folder,
            magnet.len()
        ),
    )?;

    tracing::info!(
        output_folder = %output_folder.display(),
        magnet_length = magnet.len(),
        dht_enabled = true,
        "Starting torrent receive"
    );
    let session_options = SessionOptions {
        listen: Some(ListenerOptions::default()),
        ..SessionOptions::default()
    };
    let session = Session::new_with_opts(data_dir.join("receive-cache"), session_options)
        .await
        .map_err(|error| {
            let message = format!("Could not start the receiving session: {error:#}");
            let _ = append_receiving_log(&log_path, &format!("receive failed error={message:?}"));
            message
        })?;

    let added = match session
        .add_torrent(
            AddTorrent::from_url(magnet.clone()),
            Some(AddTorrentOptions {
                output_folder: Some(output_folder.to_string_lossy().into_owned()),
                peer_limit: Some(80),
                ..AddTorrentOptions::default()
            }),
        )
        .await
    {
        Ok(added) => added,
        Err(error) => {
            session.stop().await;
            let message = format!("Could not start receiving this torrent: {error:#}");
            let _ = append_receiving_log(&log_path, &format!("receive failed error={message:?}"));
            tracing::error!(error = %format!("{error:#}"), "Could not add magnet to receiving session");
            return Err(message);
        }
    };
    let torrent = match added.into_handle() {
        Some(torrent) => torrent,
        None => {
            session.stop().await;
            let message = "The receiving session did not return a torrent handle.".to_string();
            let _ = append_receiving_log(&log_path, &format!("receive failed error={message:?}"));
            return Err(message);
        }
    };
    let info_hash = format!("{:?}", torrent.info_hash());
    let initial_log_error = append_receiving_log(
        &log_path,
        &format!(
            "torrent added info_hash={info_hash} output_folder={:?}",
            torrent.output_folder()
        ),
    )
    .err();
    if let Some(error) = &initial_log_error {
        tracing::error!(error = %error, "Could not record torrent receive start details");
    }
    tracing::info!(info_hash, "Magnet accepted; requesting torrent metadata");
    *receiving = Some(ActiveReceive {
        session,
        torrent,
        log_path,
        last_logged_at: Instant::now(),
        last_logged_state: String::new(),
        log_error: initial_log_error,
    });
    let active = receiving
        .as_mut()
        .ok_or_else(|| "The receiving session was not saved.".to_string())?;
    Ok(receiving_snapshot(active))
}

#[tauri::command]
async fn get_receiving_status(state: State<'_, AppState>) -> Result<ReceivingSnapshot, String> {
    let mut receiving = state.receiving.lock().await;
    let active = receiving
        .as_mut()
        .ok_or_else(|| "There is no active receive.".to_string())?;
    Ok(receiving_snapshot(active))
}

#[tauri::command]
async fn get_receiving_log(app: tauri::AppHandle) -> Result<ReceivingLogSnapshot, String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|error| format!("Could not locate app data folder: {error}"))?;
    let path = data_dir.join("receiving-log.txt");
    let read_result = (|| -> std::io::Result<String> {
        let mut file = std::fs::File::open(&path)?;
        let length = file.metadata()?.len();
        let offset = length.saturating_sub(MAX_RECEIVING_LOG_READ_BYTES);
        if offset > 0 {
            file.seek(SeekFrom::Start(offset))?;
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECEIVING_LOG_READ_BYTES)
            .read_to_end(&mut bytes)?;
        let mut contents = String::from_utf8_lossy(&bytes).into_owned();
        if offset > 0 {
            if let Some(newline) = contents.find('\n') {
                contents.drain(..=newline);
            } else {
                contents.clear();
            }
        }
        Ok(contents)
    })();
    let contents = match read_result {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ReceivingLogSnapshot {
                path: path.display().to_string(),
                entries: Vec::new(),
                error: None,
            });
        }
        Err(error) => {
            return Ok(ReceivingLogSnapshot {
                path: path.display().to_string(),
                entries: Vec::new(),
                error: Some(format!("Could not read receiving log: {error}")),
            });
        }
    };
    let mut entries: Vec<String> = contents
        .lines()
        .rev()
        .take(100)
        .map(str::to_string)
        .collect();
    entries.reverse();
    Ok(ReceivingLogSnapshot {
        path: path.display().to_string(),
        entries,
        error: None,
    })
}

#[tauri::command]
async fn stop_receiving(state: State<'_, AppState>) -> Result<(), String> {
    let mut receiving = state.receiving.lock().await;
    if let Some(receiving) = receiving.take() {
        let log_result = append_receiving_log(&receiving.log_path, "receive stopped by user");
        tracing::info!(info_hash = ?receiving.torrent.info_hash(), "Stopping torrent receive");
        receiving.session.stop().await;
        log_result?;
    }
    Ok(())
}

#[tauri::command]
async fn initialize_debug_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    legacy_enabled: bool,
) -> Result<DebugModeSnapshot, String> {
    let config_path = debug_mode_config_path(&app)?;
    let (enabled, migrated) = initialize_debug_mode_preference(&config_path, legacy_enabled)?;
    if migrated && enabled {
        let (preferred_directory, fallback_directory) = match debug_log_directories(&app) {
            Ok(directories) => directories,
            Err(error) => {
                let _ = persist_debug_mode(&config_path, false);
                return Err(error);
            }
        };
        if let Err(error) =
            state
                .debug_log
                .set_enabled(true, &preferred_directory, &fallback_directory)
        {
            let _ = persist_debug_mode(&config_path, false);
            return Err(error);
        }
        tracing::info!("Migrated the previous Debug mode setting; restarting for early logging");
        app.request_restart();
    }

    let (active, path, log_error) = state.debug_log.status()?;
    let error = log_error.or_else(|| {
        (enabled && !active)
            .then(|| "Debug logging is enabled but log.txt could not be opened.".to_string())
    });
    Ok(DebugModeSnapshot {
        enabled,
        log_path: path.map(|path| path.display().to_string()),
        error,
    })
}

#[tauri::command]
async fn set_debug_mode(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    let config_path = debug_mode_config_path(&app)?;
    let previous = read_debug_mode(&config_path)?;
    persist_debug_mode(&config_path, enabled)?;

    if enabled {
        let (preferred_directory, fallback_directory) = match debug_log_directories(&app) {
            Ok(directories) => directories,
            Err(error) => {
                let _ = persist_debug_mode(&config_path, previous);
                return Err(error);
            }
        };
        if let Err(error) =
            state
                .debug_log
                .set_enabled(true, &preferred_directory, &fallback_directory)
        {
            let _ = persist_debug_mode(&config_path, previous);
            return Err(error);
        }
        tracing::info!(
            enabled,
            "Debug mode changed; restarting with startup logging enabled"
        );
    } else {
        tracing::info!(
            enabled,
            "Debug mode changed; restarting with logging disabled"
        );
        if let Err(error) = state
            .debug_log
            .set_enabled(false, Path::new(""), Path::new(""))
        {
            state.debug_log.set_error(error);
        }
    }

    app.request_restart();
    Ok(())
}

#[tauri::command]
async fn write_debug_event(state: State<'_, AppState>, event: String) -> Result<(), String> {
    const MAX_EVENT_BYTES: usize = 16 * 1024;
    let event = if event.len() > MAX_EVENT_BYTES {
        let mut end = MAX_EVENT_BYTES;
        while !event.is_char_boundary(end) {
            end -= 1;
        }
        format!("{} [event truncated]", &event[..end])
    } else {
        event
    };
    let event = format!("{} frontend: {}\n", timestamp_for_log(), event.trim_end());
    state
        .debug_log
        .write_event(event.as_bytes())
        .map_err(|error| format!("Could not write debug event: {error}"))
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
        .map(|share| Arc::clone(&share.torrent_bytes))
        .ok_or_else(|| "There is no active share to save.".to_string())?;
    drop(active);

    let path = PathBuf::from(output_path);
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("torrent"))
    {
        return Err("Choose a file name ending in .torrent.".to_string());
    }
    tracing::info!(
        output_path = %path.display(),
        torrent_bytes = torrent_bytes.len(),
        "Saving torrent file"
    );
    tokio::task::spawn_blocking(move || {
        std::fs::write(&path, torrent_bytes.as_slice())
            .map_err(|error| {
                tracing::error!(output_path = %path.display(), error = %error, "Could not save torrent file");
                format!("Could not save {}: {error}", path.display())
            })
    })
    .await
    .map_err(|error| format!("Could not save the .torrent file: {error}"))?
}

#[tauri::command]
async fn get_share_status(state: State<'_, AppState>) -> Result<ShareSnapshot, String> {
    let active = state.share.lock().await;
    active
        .as_ref()
        .map(snapshot)
        .ok_or_else(|| "There is no active share.".to_string())
}

#[tauri::command]
async fn toggle_seeding(state: State<'_, AppState>) -> Result<ShareSnapshot, String> {
    let active = state.share.lock().await;
    let share = active
        .as_ref()
        .ok_or_else(|| "There is no active share.".to_string())?;
    if share.torrent.is_paused() {
        tracing::info!(torrent = %share.name, "Resuming seeding");
        share
            .session
            .unpause(&share.torrent)
            .await
            .map_err(|error| format!("Could not resume seeding: {error:#}"))?;
    } else {
        tracing::info!(torrent = %share.name, "Pausing seeding");
        share
            .session
            .pause(&share.torrent)
            .await
            .map_err(|error| format!("Could not stop seeding: {error:#}"))?;
    }
    Ok(snapshot(share))
}

#[tauri::command]
async fn clear_share(state: State<'_, AppState>) -> Result<(), String> {
    let mut active = state.share.lock().await;
    if let Some(share) = active.take() {
        tracing::info!(torrent = %share.name, "Clearing share and stopping torrent session");
        share.session.stop().await;
        if let Some(staged_source) = &share.staged_source {
            remove_staged_source(staged_source)?;
        }
    }
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let debug_log = Arc::new(DebugLog::default());
    let startup_debug_log = Arc::clone(&debug_log);
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_file(true)
        .with_line_number(true)
        .with_writer(DebugLogMakeWriter(Arc::clone(&debug_log)))
        .finish();
    if let Err(error) = tracing::subscriber::set_global_default(subscriber) {
        debug_log.set_tracing_setup_error(Some(error.to_string()));
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(AppState {
            debug_log: Arc::clone(&debug_log),
            ..AppState::default()
        })
        .setup(move |app| {
            let configured =
                debug_mode_config_path(app.handle()).and_then(|path| read_debug_mode(&path));
            match configured {
                Ok(true) => match debug_log_directories(app.handle()).and_then(
                    |(preferred_directory, fallback_directory)| {
                        startup_debug_log
                            .set_enabled(true, &preferred_directory, &fallback_directory)
                            .map(|_| ())
                    },
                ) {
                    Ok(()) => {}
                    Err(error) => startup_debug_log.set_error(error),
                },
                Ok(false) => {}
                Err(error) => startup_debug_log.set_error(error),
            }
            tracing::info!(
                app_version = env!("CARGO_PKG_VERSION"),
                librqbit_version = librqbit::version(),
                "Torrent Share started"
            );
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            parse_tracker_list_command,
            fetch_tracker_list_command,
            get_source_info,
            create_share,
            start_receiving,
            get_receiving_status,
            get_receiving_log,
            stop_receiving,
            initialize_debug_mode,
            set_debug_mode,
            write_debug_event,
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
        DebugLog, PeerDownloadLogEntry, append_peer_download_log_entry, append_receiving_log,
        format_bytes, initialize_debug_mode_preference, is_public_ip, magnet_link,
        parse_tracker_list, paths_refer_to_same_file, peer_ip, persist_debug_mode, ratio_percent,
        read_debug_mode, read_peer_download_log, remove_staged_source,
        serialize_compatible_torrent, source_size, stage_source_for_seeding, validate_magnet_link,
    };
    use std::{
        fs,
        net::{IpAddr, Ipv4Addr, Ipv6Addr},
        time::{SystemTime, UNIX_EPOCH},
    };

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
    fn receiving_accepts_bitcoin_hash_magnets_only() {
        assert!(
            validate_magnet_link(
                "magnet:?xt=urn:btih:0123456789012345678901234567890123456789&dn=sample"
            )
            .is_ok()
        );
        assert!(validate_magnet_link("https://tracker.example/announce").is_err());
        assert!(validate_magnet_link("magnet:?dn=sample").is_err());
    }

    #[test]
    fn receiving_log_appends_each_event() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "torrent-share-receiving-log-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).expect("create receiving-log test directory");
        let path = directory.join("receiving-log.txt");
        append_receiving_log(&path, "receive started").expect("append initial event");
        append_receiving_log(&path, "metadata resolved").expect("append metadata event");

        let contents = fs::read_to_string(&path).expect("read receiving log");
        assert!(contents.contains("receive started"));
        assert!(contents.contains("metadata resolved"));
        fs::remove_dir_all(directory).expect("remove receiving-log test directory");
    }

    #[test]
    fn debug_log_appends_events_only_while_enabled() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "torrent-share-debug-log-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).expect("create debug-log test directory");
        let fallback = directory.join("fallback");
        fs::create_dir_all(&fallback).expect("create debug-log fallback directory");
        let logger = DebugLog::default();

        let path = logger
            .set_enabled(true, &directory, &fallback)
            .expect("enable debug log")
            .expect("debug log path");
        logger
            .write_event(b"captured event\n")
            .expect("write debug event");
        logger
            .set_enabled(false, &directory, &fallback)
            .expect("disable debug log");
        logger
            .write_event(b"ignored event\n")
            .expect("write while disabled");
        let contents = fs::read_to_string(&path).expect("read debug log");

        assert!(contents.contains("--- Debug mode enabled:"));
        assert!(contents.contains("captured event"));
        assert!(contents.contains("--- Debug mode disabled ---"));
        assert!(!contents.contains("ignored event"));
        fs::remove_dir_all(directory).expect("remove debug-log test directory");
    }

    #[test]
    fn debug_mode_preference_persists_and_defaults_off() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "torrent-share-debug-setting-test-{}-{unique}",
            std::process::id()
        ));
        let path = directory.join("debug-mode.txt");

        assert!(!read_debug_mode(&path).expect("missing setting defaults off"));
        persist_debug_mode(&path, true).expect("save enabled setting");
        assert!(read_debug_mode(&path).expect("read enabled setting"));
        persist_debug_mode(&path, false).expect("save disabled setting");
        assert!(!read_debug_mode(&path).expect("read disabled setting"));

        fs::remove_dir_all(directory).expect("remove debug-setting test directory");
    }

    #[test]
    fn debug_mode_preference_rejects_corrupt_values() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "torrent-share-debug-setting-test-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).expect("create debug-setting test directory");
        let path = directory.join("debug-mode.txt");
        fs::write(&path, "sometimes").expect("write corrupt setting");

        assert!(read_debug_mode(&path).is_err());

        fs::remove_dir_all(directory).expect("remove debug-setting test directory");
    }

    #[test]
    fn debug_mode_migrates_legacy_setting_only_when_native_setting_is_missing() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "torrent-share-debug-migration-test-{}-{unique}",
            std::process::id()
        ));
        let path = directory.join("debug-mode.txt");

        assert_eq!(
            initialize_debug_mode_preference(&path, true).expect("migrate legacy setting"),
            (true, true)
        );
        assert_eq!(
            initialize_debug_mode_preference(&path, false).expect("keep native setting"),
            (true, false)
        );

        fs::remove_dir_all(directory).expect("remove debug-migration test directory");
    }

    #[test]
    fn byte_formatting_uses_decimal_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1_500), "1.50 KB");
        assert_eq!(format_bytes(2_000_000_000), "2.00 GB");
    }

    #[tokio::test]
    async fn serialized_torrent_file_round_trips_to_the_same_info_hash() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "torrent-share-metainfo-test-{}-{unique}.bin",
            std::process::id()
        ));
        fs::write(&path, b"torrent metainfo").expect("write source file");

        let created = librqbit::create_torrent(
            &path,
            librqbit::CreateTorrentOptions::default(),
            &librqbit::spawn_utils::BlockingSpawner::new(1),
        )
        .await
        .expect("create torrent");
        let bytes = created.as_bytes().expect("serialize torrent file");
        let decoded = librqbit::torrent_from_bytes(&bytes).expect("parse torrent file");

        assert_eq!(decoded.info_hash, created.info_hash());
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
    fn compact_magnet_omits_trackers_but_keeps_them_by_default() {
        let source = "magnet:?xt=urn:btih:a621779b5e3d486e127c3efbca9b6f8d135f52e5&tr=udp://tracker.example:6969/announce";
        let magnet = librqbit::Magnet::parse(source).unwrap();
        let regular = magnet_link(magnet, false);
        let compact = magnet_link(librqbit::Magnet::parse(source).unwrap(), true);
        assert!(regular.contains("&tr=udp://tracker.example:6969/announce"));
        assert!(!compact.contains("&tr="));
        assert!(compact.starts_with("magnet:?xt=urn:btih:"));
        assert!(compact.len() < regular.len());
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

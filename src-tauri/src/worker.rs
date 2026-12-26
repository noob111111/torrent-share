use super::{PeerSnapshot, ShareSnapshot, format_bytes, ratio_percent};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    sync::Arc,
    time::Duration,
};

#[derive(serde::Deserialize)]
struct Status {
    port: u16,
    paused: bool,
    seeding: bool,
    uploaded: u64,
    speed: u64,
    peers: Vec<(String, u64)>,
    progress: f64,
    error: Option<String>,
    log_error: Option<String>,
}

pub struct Worker {
    child: Child,
    output: BufReader<ChildStdout>,
    pub bytes: Arc<Vec<u8>>,
    pub name: String,
    pub magnet: String,
    pub total: u64,
}

#[cfg(bundled_seeder)]
pub const IMAGE: &[u8] = include_bytes!(env!("TORRENT_SHARE_SEEDER"));
#[cfg(not(bundled_seeder))]
pub const IMAGE: &[u8] = &[];

impl Worker {
    pub fn start(dir: &Path, options: serde_json::Value, bytes: Vec<u8>, name: String,
                 magnet: String, total: u64) -> Result<Self, String> {
        // Keep a stable executable path for Windows firewall rules across restarts.
        let exe = dir.join(format!("seeder-{}.exe", IMAGE.len()));
        match super::write_torrent_file(&exe, IMAGE) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(&exe).map_err(|e| e.to_string())? != IMAGE {
                    return Err(format!("Unexpected seeder contents at {}", exe.display()));
                }
            }
            Err(e) => return Err(format!("Could not install libtorrent: {e}")),
        }
        let mut command = Command::new(&exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()
            .map_err(|e| format!("Could not start libtorrent: {e}"))?;
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut worker = Self { child, output, bytes: Arc::new(bytes),
                                name, magnet, total };
        let input = worker.child.stdin.as_mut().unwrap();
        writeln!(input, "{options}").and_then(|_| input.write_all(&worker.bytes))
            .map_err(|e| format!("Could not initialize libtorrent: {e}"))?;
        Ok(worker)
    }

    pub fn status(&mut self, command: &str) -> Result<ShareSnapshot, String> {
        if command != "status" { super::diagnostics::record(command); }
        self.query(command).inspect(super::diagnostics::snapshot)
            .inspect_err(|e| super::diagnostics::record(&format!("worker failure: {e}")))
    }

    fn exchange(&mut self, command: &str) -> Result<serde_json::Value, String> {
        let mut line = String::new();
        writeln!(self.child.stdin.as_mut().unwrap(), "{command}")
            .and_then(|_| self.output.read_line(&mut line))
            .map_err(|e| format!("Could not reach libtorrent: {e}"))?;
        let reply: serde_json::Value = serde_json::from_str(&line)
            .map_err(|e| format!("Invalid libtorrent response: {e}"))?;
        if let Some(error) = reply["failure"].as_str() {
            return Err(error.to_string());
        }
        Ok(reply)
    }

    fn query(&mut self, command: &str) -> Result<ShareSnapshot, String> {
        let reply = self.exchange(command)?;
        if let Some(events) = reply["debug"].as_array() {
            for event in events { super::diagnostics::record(&event.to_string()); }
        }
        let status: Status = serde_json::from_value(reply).map_err(|e| e.to_string())?;
        let label = if status.error.is_some() { "Error" } else if status.paused { "Paused" }
                    else if status.seeding { "Seeding" } else { "Checking files" };
        Ok(ShareSnapshot {
            name: self.name.clone(), magnet: self.magnet.clone(),
            peer_port: Some(status.port),
            peers: status.peers.into_iter().map(|(address, sent)| PeerSnapshot {
                address, uploaded_human: format_bytes(sent),
            }).collect(),
            uploaded_bytes: status.uploaded, uploaded_human: format_bytes(status.uploaded),
            total_bytes: self.total, total_human: format_bytes(self.total),
            ratio_percent: ratio_percent(status.uploaded, self.total),
            check_progress_percent: (status.progress * 100.0) as u8,
            temporary_copy: false, peer_log_error: status.log_error,
            upload_speed: format!("{}/s", format_bytes(status.speed)),
            paused: status.paused, status_label: label.into(), error: status.error,
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.child.stdin.take();
        for _ in 0..100 {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[derive(Default)]
pub struct Receiver(pub std::sync::Mutex<Option<Worker>>);

#[tauri::command]
pub async fn receive_command(
    app: tauri::AppHandle,
    action: String,
    source: Option<String>,
    parent: Option<std::path::PathBuf>,
    bind_ip: Option<std::net::Ipv4Addr>,
    acknowledged: Option<bool>,
) -> Result<serde_json::Value, String> {
    use tauri::Manager;
    tokio::task::spawn_blocking(move || {
        let state = app.state::<Receiver>();
        let mut active = state.0.lock().map_err(|_| "Receiver unavailable")?;
        let command = match action.as_str() {
            "start" => {
                if IMAGE.is_empty() { return Err("This build requires the libtorrent worker.".into()); }
                if active.is_some() { return Err("Stop the current transfer first.".into()); }
                if acknowledged != Some(true) { return Err("Confirm the network notice.".into()); }
                super::adapters::validate(bind_ip)?;
                let source = source.ok_or("Choose a torrent or paste a magnet.")?;
                let parent = parent.filter(|p| p.is_absolute() && p.is_dir()).ok_or("Choose a download folder.")?;
                if !source.to_ascii_lowercase().starts_with("magnet:?") {
                    let path = Path::new(&source);
                    if !path.is_absolute() || !path.extension().is_some_and(|v| v.eq_ignore_ascii_case("torrent")) || !path.is_file() {
                        return Err("Choose a .torrent file or paste a magnet link.".into());
                    }
                }
                let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
                std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
                let options = serde_json::json!({
                    "receive": true, "source": source, "parent": parent, "bind_ip": bind_ip,
                    "local_test": app.config().identifier.ends_with(".smoketest")
                });
                *active = Some(Worker::start(&dir, options, vec![], String::new(), String::new(), 0)?);
                "status"
            }
            "stop" => {
                active.take();
                return Ok(serde_json::Value::Null);
            }
            "toggle" => "toggle",
            "status" => "status",
            _ => return Err("Unknown receiver command.".into()),
        };
        let result = active.as_mut().ok_or("No active download.")?.exchange(command);
        if !matches!(&result, Ok(reply) if reply["complete"] == false) {
            active.take();
        }
        result
    }).await.map_err(|e|e.to_string())?
}

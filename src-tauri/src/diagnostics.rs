use super::{Engine, AppState, ShareSnapshot};
use std::{fs::{File,OpenOptions}, io::Write, path::{Path, PathBuf}, sync::Mutex, time::{SystemTime, UNIX_EPOCH}};
use tauri::{Manager, State};

static LOG: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);

pub fn enabled() -> bool {
    LOG.lock().unwrap().is_some()
}

fn destination(exe_dir: &Path, desktop: impl FnOnce() -> Result<PathBuf, String>) -> Result<PathBuf,String> {
    let dir = if exe_dir.join("installed.marker").is_file() {
        desktop()?
    } else {
        exe_dir.to_owned()
    };
    Ok(dir.join("log.txt"))
}

fn line(file: &mut File, message: &str) -> std::io::Result<()> {
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
    writeln!(file, "[{timestamp} pid={}] {}", std::process::id(), message.replace(['\r','\n'], " "))
}

pub fn record(message: &str) {
    if let Some((_,file)) = LOG.lock().unwrap().as_mut() {
        let _ = line(file, message);
    }
}

pub fn check_source(source: &Path) -> Result<(),String> {
    if let Some((path,_)) = LOG.lock().unwrap().as_ref() {
        if path.canonicalize().map_err(|e| e.to_string())?.starts_with(source.canonicalize().map_err(|e|e.to_string())?) {
            return Err("The selection includes the active log.txt. Move the app or disable Debug mode first.".into());
        }
    }
    Ok(())
}

pub fn snapshot(s: &ShareSnapshot) {
    if !enabled() { return; }
    let hash = s.magnet.split('&').next().unwrap_or("").trim_start_matches("magnet:?xt=urn:btih:");
    record(&format!("state={} hash_prefix={} port={:?} size={} checked={}% peers={} uploaded={} speed={} error={:?}",
        s.status_label, hash.get(..10).unwrap_or(""), s.peer_port, s.total_bytes, s.check_progress_percent,
        s.peers.len(), s.uploaded_bytes, s.upload_speed, s.error));
    for p in s.peers.iter().take(100) {
        record(&format!("peer={} sent={}", p.address, p.uploaded_human));
    }
}

#[tauri::command]
pub async fn set_debug_mode(app: tauri::AppHandle, state: State<'_, AppState>, enabled: bool) -> Result<String,String> {
    let mut active = state.share.lock().await;
    if !enabled {
        record("debug disabled");
        *LOG.lock().unwrap() = None;
        if let Some(Engine::Libtorrent(w)) = active.as_mut() { let _ = w.status("debug_off"); }
        return Ok(String::new());
    }
    let exe = std::env::current_exe().map_err(|e|e.to_string())?;
    let path = destination(exe.parent().ok_or("Missing executable directory")?,
        || app.path().desktop_dir().map_err(|e|e.to_string()))?;
    if path.is_symlink() { return Err("Won't write to a symlink named log.txt".into()); }
    if let Some(source) = state.source.lock().unwrap().as_ref() {
        if path.parent().unwrap().canonicalize().map_err(|e|e.to_string())?.join("log.txt").starts_with(source) {
            return Err("The active share includes the debug log location.".into());
        }
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&path)
        .map_err(|e|format!("Cannot open {}: {e}",path.display()))?;
    line(&mut file, &format!("debug enabled version={} os={} arch={} backend={} timestamps=unix_ms",
        env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH,
        if super::worker::IMAGE.is_empty() {"librqbit"} else {"libtorrent"})).map_err(|e|e.to_string())?;
    *LOG.lock().unwrap() = Some((path.clone(), file));
    match active.as_mut() {
        Some(Engine::Libtorrent(w)) => {
            if let Err(e) = w.status("debug_on") { record(&format!("worker unavailable: {e}")); }
        }
        Some(Engine::Native(s)) => snapshot(&super::snapshot(s)),
        None => record("waiting for share"),
    }
    Ok(path.display().to_string())
}

#[test]
fn portable_and_installed_locations() {
    let dir = std::env::temp_dir().join(format!("ts-debug-{}",std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let desktop = || Ok(dir.join("Desktop"));
    assert_eq!(destination(&dir,desktop).unwrap(),dir.join("log.txt"));
    std::fs::write(dir.join("installed.marker"), b"").unwrap();
    assert_eq!(destination(&dir,desktop).unwrap(),dir.join("Desktop/log.txt"));
    std::fs::remove_file(dir.join("installed.marker")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

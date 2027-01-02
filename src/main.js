import { invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { isTrackerListAddress } from "./tracker-input.js";
import { groupPeerRows } from "./peer-log.js";
import "./style.css";

const DEFAULT_TRACKER_LIST =
  "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt";
const DEFAULT_TRACKERS = [
  "udp://tracker.opentrackr.org:1337/announce",
  "udp://open.demonii.com:1337/announce",
  "udp://tracker.torrent.eu.org:451/announce",
  "udp://exodus.desync.com:6969/announce",
];
const elementIds = [
  "pick-file", "pick-folder", "content-card", "panel-share", "selected-file", "selected-file-name", "selected-file-path",
  "selected-file-size", "clear-selection", "tracker-input", "add-tracker", "tracker-list",
  "tracker-list-url", "import-trackers", "peer-limit", "upload-limit", "piece-length",
  "enable-dht", "enable-upnp", "debug-mode", "debug-mode-status", "network-acknowledgment", "create-share", "form-message",
  "status-pill", "empty-state", "share-status", "share-name", "content-size", "peer-port", "magnet-link",
  "peer-count", "peer-empty", "peer-list", "compact-magnet", "compact-requirement",
  "download-log-details", "download-log-count", "download-log-path", "copy-log-path", "download-log-empty",
  "download-log-list", "download-log-message",
  "copy-magnet", "copy-feedback", "save-torrent", "torrent-feedback", "check-progress",
  "check-progress-value", "check-progress-bar", "uploaded-value", "speed-value", "ratio-value",
  "ratio-bar", "stop-share", "clear-share", "share-message",
  "receive-magnet", "receive-folder-path", "choose-receive-folder", "receive-network-acknowledgment",
  "start-receiving", "receive-form-message", "receive-status-pill", "receive-empty", "receive-progress",
  "receive-name", "receive-info-hash", "receive-output-folder", "receive-bytes", "receive-progress-bar",
  "receive-progress-value", "receive-total-size", "receive-speed", "receive-peer-count", "receive-error",
  "stop-receiving", "receive-log-path", "copy-receive-log-path", "receive-activity",
];
const elements = Object.fromEntries(elementIds.map((id) => [id, document.getElementById(id)]));
elements["download-log-details"].open = false;

let sourcePath = "";
let receiveFolder = localStorage.getItem("torrent-share.receiveFolder") || "";
let trackerUrls = loadTrackers();
let activeShare = false;
let activeReceive = false;
let receiveStopped = false;
let lastReceiveLog = "";
let receiveTimer;
let statusTimer;
let sourceLookup = 0;
let peerLabels = loadPeerLabels();
let peerDownloadLog;
let debugModeEnabled = false;

function loadPeerLabels() {
  try {
    const saved = JSON.parse(localStorage.getItem("torrent-share.peerLabels") || "{}");
    return saved && typeof saved === "object" && !Array.isArray(saved) ? saved : {};
  } catch {
    return {};
  }
}

function loadTrackers() {
  const savedTrackers = localStorage.getItem("torrent-share.trackers");
  if (savedTrackers === null) return [...DEFAULT_TRACKERS];
  try {
    const saved = JSON.parse(savedTrackers);
    return Array.isArray(saved) ? saved.filter((value) => typeof value === "string") : [];
  } catch {
    return [...DEFAULT_TRACKERS];
  }
}

function saveSettings() {
  localStorage.setItem("torrent-share.trackers", JSON.stringify(trackerUrls));
  localStorage.setItem("torrent-share.peerLimit", elements["peer-limit"].value);
  localStorage.setItem("torrent-share.uploadLimit", elements["upload-limit"].value);
  localStorage.setItem("torrent-share.pieceLength", elements["piece-length"].value);
  localStorage.setItem("torrent-share.dht", String(elements["enable-dht"].checked));
  localStorage.setItem("torrent-share.upnp", String(elements["enable-upnp"].checked));
  localStorage.setItem("torrent-share.compactMagnet", String(elements["compact-magnet"].checked));
  localStorage.setItem("torrent-share.trackerListUrl", elements["tracker-list-url"].value);
}

function restoreSettings() {
  const peerLimit = localStorage.getItem("torrent-share.peerLimit");
  const uploadLimit = localStorage.getItem("torrent-share.uploadLimit");
  const pieceLength = localStorage.getItem("torrent-share.pieceLength");
  const dht = localStorage.getItem("torrent-share.dht");
  const upnp = localStorage.getItem("torrent-share.upnp");
  const compactMagnet = localStorage.getItem("torrent-share.compactMagnet");
  const listUrl = localStorage.getItem("torrent-share.trackerListUrl");
  if (peerLimit) elements["peer-limit"].value = peerLimit;
  if (uploadLimit !== null) elements["upload-limit"].value = uploadLimit;
  if (pieceLength) elements["piece-length"].value = pieceLength;
  if (dht !== null) elements["enable-dht"].checked = dht === "true";
  if (upnp !== null) elements["enable-upnp"].checked = upnp === "true";
  if (compactMagnet === "true") elements["compact-magnet"].checked = true;
  elements["tracker-list-url"].value = listUrl || DEFAULT_TRACKER_LIST;
}

async function initializeDebugMode() {
  elements["debug-mode"].disabled = true;
  try {
    const legacyEnabled = localStorage.getItem("torrent-share.debugMode") === "true";
    const snapshot = await invoke("initialize_debug_mode", { legacyEnabled });
    localStorage.removeItem("torrent-share.debugMode");
    debugModeEnabled = snapshot.enabled;
    elements["debug-mode"].checked = snapshot.enabled;
    elements["debug-mode-status"].dataset.kind = snapshot.error ? "error" : "";
    elements["debug-mode-status"].textContent = snapshot.error
      ? snapshot.error
      : snapshot.enabled
        ? `Debug mode is active. Startup logs are being written to ${snapshot.log_path || "log.txt"}.`
        : "Debug mode is off.";
  } catch (error) {
    elements["debug-mode-status"].dataset.kind = "error";
    elements["debug-mode-status"].textContent = `Couldn't read debug mode: ${error}`;
  } finally {
    elements["debug-mode"].disabled = false;
  }
}

async function setDebugMode(enabled) {
  elements["debug-mode-status"].dataset.kind = "";
  debugModeEnabled = enabled;
  elements["debug-mode-status"].textContent = enabled
    ? "Restarting with Debug mode on. Startup logging will begin before the app opens…"
    : "Restarting with Debug mode off…";
  try {
    await invoke("set_debug_mode", { enabled });
  } catch (error) {
    debugModeEnabled = !enabled;
    elements["debug-mode"].checked = !enabled;
    elements["debug-mode-status"].dataset.kind = "error";
    elements["debug-mode-status"].textContent = `Couldn't change Debug mode: ${error}`;
  }
}

function showMessage(message, kind = "info") {
  elements["form-message"].textContent = message;
  elements["form-message"].dataset.kind = kind;
}

function reportDebugEvent(event) {
  if (!debugModeEnabled) return;
  void invoke("write_debug_event", { event }).catch((error) => {
    console.error("Could not write Torrent Share debug event:", error);
  });
}

window.addEventListener("error", (event) => {
  reportDebugEvent(
    `Frontend error: ${event.message} at ${event.filename}:${event.lineno}:${event.colno}`,
  );
});
window.addEventListener("unhandledrejection", (event) => {
  reportDebugEvent(`Unhandled frontend rejection: ${String(event.reason)}`);
});

function basename(path) {
  return path.split(/[\\/]/).filter(Boolean).at(-1) || path;
}

function renderTrackers() {
  elements["tracker-list"].replaceChildren();
  for (const [index, tracker] of trackerUrls.entries()) {
    const item = document.createElement("li");
    item.className = "tracker-item";
    const text = document.createElement("span");
    text.textContent = tracker;
    text.title = tracker;
    const remove = document.createElement("button");
    remove.type = "button";
    remove.className = "icon-button tracker-remove";
    remove.setAttribute("aria-label", `Remove ${tracker}`);
    remove.textContent = "×";
    remove.addEventListener("click", () => {
      trackerUrls.splice(index, 1);
      saveSettings();
      renderTrackers();
      updateCreateButton();
    });
    item.append(text, remove);
    elements["tracker-list"].append(item);
  }
}

function updateCreateButton() {
  const dhtEnabled = elements["enable-dht"].checked;
  const compactMagnet = elements["compact-magnet"].checked;
  const discoveryAvailable = compactMagnet
    ? dhtEnabled
    : trackerUrls.length > 0 || dhtEnabled;
  elements["compact-requirement"].hidden = !compactMagnet || dhtEnabled;
  elements["create-share"].disabled = !(
    sourcePath &&
    elements["network-acknowledgment"].checked &&
    discoveryAvailable &&
    !activeShare
  );
}

function setActiveTab(tabName, focusTab = false) {
  for (const tab of document.querySelectorAll("[data-tab]")) {
    const active = tab.dataset.tab === tabName;
    tab.classList.toggle("is-active", active);
    tab.setAttribute("aria-selected", String(active));
    tab.tabIndex = active ? 0 : -1;
    if (active && focusTab) tab.focus();
  }
  for (const panel of document.querySelectorAll("[data-panel]")) {
    panel.hidden = panel.dataset.panel !== tabName;
  }
}

function formatBytes(bytes) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = Number(bytes);
  let unitIndex = 0;
  while (value >= 1000 && unitIndex < units.length - 1) {
    value /= 1000;
    unitIndex += 1;
  }
  return `${value.toFixed(unitIndex === 0 ? 0 : 2)} ${units[unitIndex]}`;
}

function setStatus(label, variant) {
  elements["status-pill"].className = `status-pill status-${variant}`;
  elements["status-pill"].lastChild.textContent = ` ${label}`;
}

function setReceivingStatus(label, variant) {
  elements["receive-status-pill"].className = `status-pill status-${variant}`;
  elements["receive-status-pill"].lastChild.textContent = ` ${label}`;
}

function updateReceiveButton() {
  elements["receive-folder-path"].textContent = receiveFolder || "Choose a folder on this computer";
  elements["receive-folder-path"].title = receiveFolder;
  elements["start-receiving"].disabled = Boolean(
    activeReceive ||
    !elements["receive-magnet"].value.trim() ||
    !receiveFolder ||
    !elements["receive-network-acknowledgment"].checked
  );
}

function renderReceivingStatus(snapshot) {
  elements["receive-empty"].hidden = true;
  elements["receive-progress"].hidden = false;
  elements["receive-name"].textContent = snapshot.name || "Waiting for torrent metadata";
  elements["receive-info-hash"].textContent = snapshot.info_hash || "—";
  elements["receive-output-folder"].textContent = snapshot.output_folder || receiveFolder || "—";
  elements["receive-output-folder"].title = snapshot.output_folder || receiveFolder;
  elements["receive-bytes"].textContent = snapshot.downloaded_human;
  elements["receive-progress-bar"].style.width = `${Math.min(Number(snapshot.progress_percent) || 0, 100)}%`;
  elements["receive-progress-value"].textContent = snapshot.total_bytes
    ? `${(Number(snapshot.progress_percent) || 0).toFixed(1)}%`
    : "Waiting for metadata";
  elements["receive-total-size"].textContent = snapshot.total_bytes
    ? `of ${snapshot.total_human}`
    : "Size unknown";
  elements["receive-speed"].textContent = snapshot.download_speed || "0 B/s";
  elements["receive-peer-count"].textContent =
    `${snapshot.connected_peers} connected · ${snapshot.connecting_peers} connecting`;
  elements["receive-error"].textContent = snapshot.error || snapshot.log_error || "";
  const label = receiveStopped ? "Stopped" : snapshot.status_label;
  const variant = receiveStopped ? "paused" : snapshot.error ? "error" : snapshot.status_label === "Complete" ? "live" : "working";
  setReceivingStatus(label, variant);
  elements["stop-receiving"].hidden = !activeReceive;
  elements["start-receiving"].disabled = activeReceive;
}

async function refreshReceivingStatus() {
  if (!activeReceive) return;
  try {
    const snapshot = await invoke("get_receiving_status");
    renderReceivingStatus(snapshot);
  } catch (error) {
    activeReceive = false;
    receiveStopped = true;
    elements["receive-error"].textContent = `Receiver status is unavailable: ${error}`;
    elements["stop-receiving"].hidden = true;
    setReceivingStatus("Stopped", "error");
    updateReceiveButton();
  }
}

async function refreshReceivingLog() {
  try {
    const log = await invoke("get_receiving_log");
    elements["receive-log-path"].textContent = log.path;
    const activity = log.error || (log.entries.length
      ? log.entries.join("\n")
      : "No receive attempt yet.");
    if (activity !== lastReceiveLog) {
      elements["receive-activity"].textContent = activity;
      lastReceiveLog = activity;
    }
  } catch (error) {
    elements["receive-activity"].textContent = `Couldn't read receiver activity: ${error}`;
  }
}

async function chooseReceiveFolder() {
  try {
    const selection = await open({ directory: true, multiple: false });
    if (typeof selection !== "string") return;
    receiveFolder = selection;
    localStorage.setItem("torrent-share.receiveFolder", selection);
    updateReceiveButton();
  } catch (error) {
    elements["receive-form-message"].dataset.kind = "error";
    elements["receive-form-message"].textContent = `Couldn't open the folder picker: ${error}`;
  }
}

async function startReceiving() {
  const magnet = elements["receive-magnet"].value.trim();
  if (!magnet || !receiveFolder || !elements["receive-network-acknowledgment"].checked) return;
  elements["start-receiving"].disabled = true;
  elements["receive-form-message"].dataset.kind = "";
  elements["receive-form-message"].textContent = "Starting receiver…";
  try {
    const snapshot = await invoke("start_receiving", {
      magnet,
      outputFolder: receiveFolder,
      networkAcknowledged: true,
    });
    activeReceive = true;
    receiveStopped = false;
    renderReceivingStatus(snapshot);
    elements["receive-form-message"].textContent = "Receiver started. Leave Torrent Share open while it connects and downloads.";
    await refreshReceivingLog();
    updateReceiveButton();
    clearInterval(receiveTimer);
    receiveTimer = setInterval(() => {
      void refreshReceivingStatus();
      void refreshReceivingLog();
    }, 1000);
  } catch (error) {
    elements["receive-form-message"].dataset.kind = "error";
    elements["receive-form-message"].textContent = String(error);
    updateReceiveButton();
    await refreshReceivingLog();
  }
}

async function stopReceiving() {
  elements["stop-receiving"].disabled = true;
  try {
    await invoke("stop_receiving");
    activeReceive = false;
    receiveStopped = true;
    setReceivingStatus("Stopped", "paused");
    elements["stop-receiving"].hidden = true;
    elements["receive-form-message"].textContent = "Receiving stopped.";
    clearInterval(receiveTimer);
    updateReceiveButton();
  } catch (error) {
    activeReceive = false;
    receiveStopped = true;
    setReceivingStatus("Stopped", "error");
    elements["stop-receiving"].hidden = true;
    elements["receive-form-message"].dataset.kind = "error";
    elements["receive-form-message"].textContent = `Receiver stopped, but a final log entry could not be saved: ${error}`;
    clearInterval(receiveTimer);
    updateReceiveButton();
  } finally {
    elements["stop-receiving"].disabled = false;
    await refreshReceivingLog();
  }
}

function renderStatus(snapshot) {
  elements["empty-state"].hidden = true;
  elements["share-status"].hidden = false;
  elements["share-name"].textContent = snapshot.name;
  elements["content-size"].textContent = snapshot.total_human;
  const checking = snapshot.status_label === "Checking files";
  const checkProgress = Number(snapshot.check_progress_percent) || 0;
  elements["check-progress"].hidden = !checking;
  elements["check-progress-value"].textContent = `${checkProgress}%`;
  elements["check-progress-bar"].style.width = `${checkProgress}%`;
  elements["peer-port"].textContent = snapshot.peer_port ? String(snapshot.peer_port) : "Unavailable";
  const peers = snapshot.peers || [];
  elements["peer-count"].textContent = String(peers.length);
  elements["peer-empty"].hidden = peers.length > 0;
  elements["peer-list"].replaceChildren();
  for (const peer of peers) {
    const item = document.createElement("li");
    item.className = "peer-item";
    const address = document.createElement("span");
    address.className = "peer-address";
    address.textContent = peer.address;
    const uploaded = document.createElement("span");
    uploaded.className = "peer-uploaded";
    uploaded.textContent = `${peer.uploaded_human} sent`;
    item.append(address, uploaded);
    elements["peer-list"].append(item);
  }
  elements["selected-file-size"].textContent = snapshot.total_human;
  elements["magnet-link"].value = snapshot.magnet;
  elements["uploaded-value"].textContent = snapshot.uploaded_human;
  elements["speed-value"].textContent = snapshot.upload_speed;
  const ratio = Number(snapshot.ratio_percent) || 0;
  elements["ratio-value"].textContent = `${ratio.toFixed(1)}%`;
  elements["ratio-bar"].style.width = `${Math.min(ratio, 100)}%`;
  elements["ratio-bar"].classList.toggle("ratio-overflow", ratio > 100);
  const paused = snapshot.paused;
  elements["stop-share"].textContent = paused ? "Resume seeding" : "Stop seeding";
  elements["stop-share"].classList.toggle("button-resume", paused);
  elements["clear-share"].disabled = !paused;
  elements["share-message"].textContent = snapshot.error || "";
  elements["download-log-message"].textContent = snapshot.peer_log_error || "";
  setStatus(snapshot.status_label, snapshot.error ? "error" : paused ? "paused" : "live");
}

function renderPeerDownloadLog(log) {
  peerDownloadLog = log;
  elements["download-log-count"].textContent =
    `${log.peers.length} IP${log.peers.length === 1 ? "" : "s"} · ${log.total_entries} uploads`;
  elements["download-log-path"].textContent = log.path;
  elements["download-log-list"].replaceChildren();
  elements["download-log-empty"].hidden = log.peers.length > 0;
  for (const group of groupPeerRows(log.peers, peerLabels)) {
    const section = document.createElement("section");
    section.className = "download-log-group";
    const heading = document.createElement("h3");
    heading.textContent = group.name || "Other IPs";
    section.append(heading);
    for (const peer of group.peers) {
      const item = document.createElement("div");
      item.className = "download-log-item";
      const address = document.createElement("code");
      address.className = "download-log-address";
      address.textContent = peer.ip;
      address.title = peer.latest_address;

      const name = document.createElement("input");
      name.type = "text";
      name.maxLength = 80;
      name.placeholder = "Name this IP";
      name.setAttribute("aria-label", `Name for IP ${peer.ip}`);
      name.value = peer.name;
      name.addEventListener("change", () => updatePeerLabel(peer.ip, "name", name.value));

      const groupInput = document.createElement("input");
      groupInput.type = "text";
      groupInput.maxLength = 80;
      groupInput.placeholder = "Group (optional)";
      groupInput.setAttribute("aria-label", `Group for IP ${peer.ip}`);
      groupInput.value = peer.group;
      groupInput.addEventListener("change", () => updatePeerLabel(peer.ip, "group", groupInput.value));

      const stats = document.createElement("span");
      stats.className = "download-log-stats";
      const amount = document.createElement("span");
      amount.textContent =
        `${formatBytes(peer.uploaded_bytes)} observed · ${peer.record_count} upload${peer.record_count === 1 ? "" : "s"}`;
      const lastSeen = document.createElement("time");
      lastSeen.dateTime = new Date(peer.last_seen_unix_ms).toISOString();
      lastSeen.textContent = new Date(peer.last_seen_unix_ms).toLocaleString();
      stats.append(amount, lastSeen);
      item.append(address, name, groupInput, stats);
      section.append(item);
    }
    elements["download-log-list"].append(section);
  }
}

function updatePeerLabel(ip, field, value) {
  const annotation = { ...(peerLabels[ip] || {}) };
  const normalized = value.trim();
  if (normalized) annotation[field] = normalized;
  else delete annotation[field];
  if (annotation.name || annotation.group) peerLabels[ip] = annotation;
  else delete peerLabels[ip];
  localStorage.setItem("torrent-share.peerLabels", JSON.stringify(peerLabels));
  if (peerDownloadLog) renderPeerDownloadLog(peerDownloadLog);
}

async function refreshStatus() {
  if (!activeShare) return;
  try {
    renderStatus(await invoke("get_share_status"));
  } catch (error) {
    reportDebugEvent(`Could not refresh share status: ${String(error)}`);
    elements["share-message"].textContent = String(error);
    setStatus("Status unavailable", "error");
  }
}

async function refreshPeerDownloadLog() {
  try {
    renderPeerDownloadLog(await invoke("get_peer_download_log"));
  } catch (error) {
    elements["download-log-message"].textContent = `Couldn't read the peer log: ${error}`;
  }
}

async function chooseSource(directory) {
  try {
    const selection = await open({ directory, multiple: false });
    if (typeof selection !== "string") return;
    await selectSource(selection);
  } catch (error) {
    reportDebugEvent(`Could not open the file picker: ${String(error)}`);
    showMessage(`Couldn't open the picker: ${error}`, "error");
  }
}

async function selectSource(selection) {
  if (activeShare) {
    showMessage("Stop and clear the current share before choosing new content.", "error");
    return;
  }
  sourcePath = selection;
  reportDebugEvent(`Selected source: ${selection}`);
  const lookup = ++sourceLookup;
  elements["selected-file-name"].textContent = basename(selection);
  elements["selected-file-path"].textContent = selection;
  elements["selected-file-size"].textContent = "Checking size…";
  elements["selected-file"].hidden = false;
  showMessage("");
  updateCreateButton();
  try {
    const sourceInfo = await invoke("get_source_info", { sourcePath: selection });
    if (lookup === sourceLookup && sourcePath === selection) {
      elements["selected-file-name"].textContent = sourceInfo.name;
      elements["selected-file-size"].textContent = sourceInfo.size_human;
    }
  } catch (error) {
    reportDebugEvent(`Could not inspect selected source ${selection}: ${String(error)}`);
    if (lookup === sourceLookup) {
      sourcePath = "";
      elements["selected-file"].hidden = true;
      updateCreateButton();
      showMessage(`Couldn't use the selected file or folder: ${error}`, "error");
    }
  }
}

function handleDropEvent(event) {
  const { type, paths = [] } = event.payload;
  const shareTabActive = !elements["panel-share"].hidden;
  if (type === "enter" || type === "over") {
    elements["content-card"].classList.toggle("is-drag-over", shareTabActive);
    return;
  }
  elements["content-card"].classList.remove("is-drag-over");
  if (type !== "drop" || !shareTabActive) return;
  reportDebugEvent(`File drop received: ${JSON.stringify(paths)}`);
  if (paths.length !== 1) {
    showMessage("Drop one file or folder at a time.", "error");
    return;
  }
  void selectSource(paths[0]);
}

function appendTrackers(parsed) {
  const known = new Set(trackerUrls);
  const added = parsed.filter((tracker) => !known.has(tracker));
  trackerUrls.push(...added);
  saveSettings();
  renderTrackers();
  updateCreateButton();
  return added.length;
}

async function addTrackerInput() {
  const input = elements["tracker-input"].value.trim();
  if (!input) {
    showMessage("Paste a tracker URL or a .txt tracker-list link first.", "error");
    return;
  }
  elements["add-tracker"].disabled = true;
  try {
    const parsed = isTrackerListAddress(input)
      ? await invoke("fetch_tracker_list_command", { url: input })
      : await invoke("parse_tracker_list_command", { input });
    const added = appendTrackers(parsed);
    elements["tracker-input"].value = "";
    showMessage(
      added === 0
        ? "Those trackers are already in your list."
        : `Added ${added} tracker${added === 1 ? "" : "s"}${isTrackerListAddress(input) ? " from the list" : ""}.`,
      "success",
    );
  } catch (error) {
    showMessage(String(error), "error");
  } finally {
    elements["add-tracker"].disabled = false;
  }
}

async function importTrackers() {
  elements["import-trackers"].disabled = true;
  elements["import-trackers"].textContent = "Fetching…";
  try {
    const imported = await invoke("fetch_tracker_list_command", {
      url: elements["tracker-list-url"].value,
    });
    const added = appendTrackers(imported);
    showMessage(
      added ? `Added ${added} tracker${added === 1 ? "" : "s"}.` : "Those trackers are already in your list.",
      "success",
    );
  } catch (error) {
    showMessage(String(error), "error");
  } finally {
    elements["import-trackers"].disabled = false;
    elements["import-trackers"].textContent = "Fetch list";
  }
}

async function createShare() {
  if (!sourcePath) return;
  reportDebugEvent(
    `Create share requested: path=${sourcePath}; trackers=${JSON.stringify(trackerUrls)}; pieceLength=${elements["piece-length"].value}; peerLimit=${elements["peer-limit"].value}; uploadLimitKiB=${elements["upload-limit"].value}; dht=${elements["enable-dht"].checked}; upnp=${elements["enable-upnp"].checked}; compactMagnet=${elements["compact-magnet"].checked}`,
  );
  activeShare = true;
  updateCreateButton();
  elements["copy-feedback"].textContent = "";
  elements["torrent-feedback"].textContent = "";
  elements["create-share"].querySelector("span").textContent = "Checking files…";
  showMessage("Checking and hashing your files on this device. Large folders can take a while.");
  setStatus("Preparing", "working");
  try {
    const snapshot = await invoke("create_share", {
      sourcePath,
      trackers: trackerUrls,
      pieceLength: Number(elements["piece-length"].value),
      peerLimit: Number(elements["peer-limit"].value),
      uploadLimitKib: Number(elements["upload-limit"].value),
      dhtEnabled: elements["enable-dht"].checked,
      upnpEnabled: elements["enable-upnp"].checked,
      compactMagnet: elements["compact-magnet"].checked,
      networkAcknowledged: elements["network-acknowledgment"].checked,
    });
    renderStatus(snapshot);
    showMessage(
      snapshot.temporary_copy
        ? "A temporary local copy is being seeded because the original file is locked or read-only. Send the magnet link or save the .torrent file."
        : "Your torrent is ready. Send the magnet link or save the .torrent file.",
      "success",
    );
    clearInterval(statusTimer);
    statusTimer = setInterval(refreshStatus, 1000);
  } catch (error) {
    reportDebugEvent(`Create share failed: ${String(error)}`);
    activeShare = false;
    setStatus("Not sharing", "idle");
    showMessage(String(error), "error");
  } finally {
    elements["create-share"].querySelector("span").textContent = "Create torrent & start seeding";
    updateCreateButton();
  }
}

async function toggleSeeding() {
  try {
    renderStatus(await invoke("toggle_seeding"));
  } catch (error) {
    reportDebugEvent(`Could not toggle seeding: ${String(error)}`);
    elements["share-message"].textContent = String(error);
  }
}

async function clearShare() {
  try {
    await invoke("clear_share");
    clearInterval(statusTimer);
    statusTimer = undefined;
    activeShare = false;
    elements["share-status"].hidden = true;
    elements["empty-state"].hidden = false;
    elements["magnet-link"].value = "";
    setStatus("Not sharing", "idle");
    showMessage("The share was cleared. Your original files were not changed.", "success");
    updateCreateButton();
  } catch (error) {
    reportDebugEvent(`Could not clear share: ${String(error)}`);
    showMessage(String(error), "error");
  }
}

elements["pick-file"].addEventListener("click", () => chooseSource(false));
elements["pick-folder"].addEventListener("click", () => chooseSource(true));
elements["clear-selection"].addEventListener("click", () => {
  sourcePath = "";
  sourceLookup += 1;
  elements["selected-file"].hidden = true;
  elements["network-acknowledgment"].checked = false;
  updateCreateButton();
});
elements["add-tracker"].addEventListener("click", addTrackerInput);
elements["tracker-input"].addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    addTrackerInput();
  }
});
elements["import-trackers"].addEventListener("click", importTrackers);
elements["create-share"].addEventListener("click", createShare);
elements["stop-share"].addEventListener("click", toggleSeeding);
elements["clear-share"].addEventListener("click", clearShare);
elements["copy-magnet"].addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(elements["magnet-link"].value);
    elements["copy-feedback"].textContent = "Copied";
  } catch {
    elements["magnet-link"].select();
    elements["copy-feedback"].textContent = "Link selected — copy it with Ctrl+C";
  }
});
elements["copy-log-path"].addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(elements["download-log-path"].textContent);
    elements["download-log-message"].textContent = "Log file path copied.";
  } catch (error) {
    elements["download-log-message"].textContent = `Couldn't copy the log path: ${error}`;
  }
});
elements["save-torrent"].addEventListener("click", async () => {
  try {
    const outputPath = await save({
      defaultPath: `${elements["share-name"].textContent || "share"}.torrent`,
      filters: [{ name: "BitTorrent file", extensions: ["torrent"] }],
    });
    if (!outputPath) return;
    await invoke("save_torrent_file", { outputPath });
    reportDebugEvent(`Saved torrent file: ${outputPath}`);
    elements["torrent-feedback"].textContent = `Saved ${basename(outputPath)}`;
  } catch (error) {
    reportDebugEvent(`Could not save torrent file: ${String(error)}`);
    elements["share-message"].textContent = String(error);
  }
});
elements["choose-receive-folder"].addEventListener("click", chooseReceiveFolder);
elements["receive-magnet"].addEventListener("input", updateReceiveButton);
elements["receive-network-acknowledgment"].addEventListener("change", updateReceiveButton);
elements["start-receiving"].addEventListener("click", startReceiving);
elements["stop-receiving"].addEventListener("click", stopReceiving);
elements["copy-receive-log-path"].addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(elements["receive-log-path"].textContent);
    elements["copy-receive-log-path"].textContent = "Copied";
    setTimeout(() => {
      elements["copy-receive-log-path"].textContent = "Copy path";
    }, 1400);
  } catch (error) {
    elements["receive-form-message"].dataset.kind = "error";
    elements["receive-form-message"].textContent = `Couldn't copy the log path: ${error}`;
  }
});

for (const tab of document.querySelectorAll("[data-tab]")) {
  tab.addEventListener("click", () => setActiveTab(tab.dataset.tab));
  tab.addEventListener("keydown", (event) => {
    const tabs = [...document.querySelectorAll("[data-tab]")];
    const current = tabs.indexOf(tab);
    const next = event.key === "ArrowRight" ? (current + 1) % tabs.length
      : event.key === "ArrowLeft" ? (current + tabs.length - 1) % tabs.length
        : event.key === "Home" ? 0
          : event.key === "End" ? tabs.length - 1
            : -1;
    if (next >= 0) {
      event.preventDefault();
      setActiveTab(tabs[next].dataset.tab, true);
    }
  });
}

for (const tipButton of document.querySelectorAll(".tip-trigger")) {
  tipButton.addEventListener("click", () => {
    const tip = document.getElementById(tipButton.getAttribute("aria-controls"));
    const shouldShow = tip.hidden;
    for (const other of document.querySelectorAll(".setting-tip")) other.hidden = true;
    for (const other of document.querySelectorAll(".tip-trigger")) other.setAttribute("aria-expanded", "false");
    tip.hidden = !shouldShow;
    tipButton.setAttribute("aria-expanded", String(shouldShow));
  });
}
document.addEventListener("click", (event) => {
  if (event.target.closest(".setting-label-row, .toggle-setting")) return;
  for (const tip of document.querySelectorAll(".setting-tip")) tip.hidden = true;
  for (const button of document.querySelectorAll(".tip-trigger")) button.setAttribute("aria-expanded", "false");
});

for (const control of ["peer-limit", "upload-limit", "piece-length", "enable-dht", "enable-upnp", "compact-magnet", "tracker-list-url"]) {
  elements[control].addEventListener("change", () => {
    saveSettings();
    updateCreateButton();
  });
}
elements["network-acknowledgment"].addEventListener("change", updateCreateButton);
elements["debug-mode"].addEventListener("change", () => {
  void setDebugMode(elements["debug-mode"].checked);
});
void getCurrentWebview().onDragDropEvent(handleDropEvent).catch((error) => {
  showMessage(`File drag and drop is unavailable: ${error}`, "error");
});

restoreSettings();
renderTrackers();
updateCreateButton();
updateReceiveButton();
void initializeDebugMode();
void refreshPeerDownloadLog();
void refreshReceivingLog();
setInterval(refreshPeerDownloadLog, 2000);

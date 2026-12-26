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
  "enable-dht", "enable-upnp", "network-acknowledgment", "create-share", "form-message",
  "status-pill", "empty-state", "share-status", "share-name", "content-size", "peer-port", "magnet-link",
  "network-adapter", "adapter-note", "refresh-adapters", "debug-mode", "debug-path", "peer-count", "compact-magnet", "peer-empty", "peer-list", "discovery-note", "magnet-discovery",
  "download-log-details", "download-log-count", "download-log-path", "copy-log-path", "download-log-empty",
  "download-log-list", "download-log-message", "tracker-message",
  "copy-magnet", "copy-feedback", "save-torrent", "torrent-feedback", "check-progress",
  "check-progress-value", "check-progress-bar", "uploaded-value", "speed-value", "ratio-value",
  "ratio-bar", "stop-share", "clear-share", "share-message",
];
const elements = Object.fromEntries(elementIds.map((id) => [id, document.getElementById(id)]));
elements["download-log-details"].open = false;

let sourcePath = "";
let trackerUrls = loadTrackers();
let activeShare = false;
let statusTimer;
let sourceLookup = 0;
let sourceReady = false;
let shareActionPending = false;
let statusRequest;
let logRequestPending = false;
let peerLabels = loadPeerLabels();
let peerDownloadLog;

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
  localStorage.setItem("torrent-share.trackerListUrl", elements["tracker-list-url"].value);
}

function restoreSettings() {
  const peerLimit = localStorage.getItem("torrent-share.peerLimit");
  const uploadLimit = localStorage.getItem("torrent-share.uploadLimit");
  const pieceLength = localStorage.getItem("torrent-share.pieceLength");
  const dht = localStorage.getItem("torrent-share.dht");
  const upnp = localStorage.getItem("torrent-share.upnp");
  const listUrl = localStorage.getItem("torrent-share.trackerListUrl");
  if (peerLimit) elements["peer-limit"].value = peerLimit;
  if (uploadLimit !== null) elements["upload-limit"].value = uploadLimit;
  if (pieceLength) elements["piece-length"].value = pieceLength;
  if (dht !== null) elements["enable-dht"].checked = dht === "true";
  if (upnp !== null) elements["enable-upnp"].checked = upnp === "true";
  elements["tracker-list-url"].value = listUrl || DEFAULT_TRACKER_LIST;
}

function showMessage(message, kind = "info") {
  elements["form-message"].textContent = message;
  elements["form-message"].dataset.kind = kind;
}

function showTrackerMessage(message, kind = "info") {
  elements["tracker-message"].textContent = message;
  elements["tracker-message"].dataset.kind = kind;
}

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

const adapter = elements["network-adapter"];
let loadingAdapters = false;
let receiving = false;

function describeAdapter() {
  elements["adapter-note"].textContent = adapter.value
    ? "IPv4 only. Peers and trackers may see your public IP outside the VPN. VPN routing rules can still apply."
    : "Uses all available interfaces. Choose a specific IPv4 address before starting a share.";
}

async function refreshAdapters() {
  if (activeShare || receiving || loadingAdapters) return;
  const previous = adapter.value;
  loadingAdapters = true;
  updateCreateButton();
  try {
    const list = await invoke("network_adapters");
    adapter.replaceChildren(new Option("Automatic (all interfaces)", ""));
    for (const { name, ip } of list) adapter.add(new Option(name + " (" + ip + ")", ip));
    if (previous && !list.some(item => item.ip === previous)) {
      const missing = new Option("Unavailable (" + previous + ")", previous);
      missing.disabled = true;
      adapter.add(missing);
    }
    adapter.value = previous;
    describeAdapter();
    if (adapter.selectedOptions[0]?.disabled) {
      elements["adapter-note"].textContent = "Address unavailable. Choose another adapter before sharing.";
    } else if (!list.length) {
      elements["adapter-note"].textContent = "No selectable IPv4 adapters in this session.";
    }
  } catch (error) {
    elements["adapter-note"].textContent = String(error);
  } finally {
    loadingAdapters = false;
    updateCreateButton();
    refreshReceiver();
  }
}

adapter.addEventListener("change", () => {
  describeAdapter();
  elements["network-acknowledgment"].checked = false;
  updateCreateButton();
});
elements["refresh-adapters"].addEventListener("click", refreshAdapters);

function updateCreateButton() {
  adapter.disabled = activeShare || receiving || loadingAdapters;
  elements["refresh-adapters"].disabled = adapter.disabled;
  const dhtEnabled = elements["enable-dht"].checked;
  const hasTrackers = trackerUrls.length > 0;
  elements["compact-magnet"].disabled = !(fullMagnet ? shareDht : dhtEnabled);
  const discoveryAvailable = hasTrackers || dhtEnabled;
  elements["discovery-note"].hidden = hasTrackers;
  elements["discovery-note"].textContent = dhtEnabled
    ? "Without a tracker, the recipient will need DHT to find the share."
    : "Add a tracker or enable DHT before creating a share.";
  elements["pick-file"].disabled = activeShare;
  elements["pick-folder"].disabled = activeShare;
  elements["clear-selection"].disabled = activeShare;
  elements["create-share"].disabled = !(
    !loadingAdapters && !adapter.selectedOptions[0]?.disabled &&
    sourceReady &&
    elements["upload-limit"].validity.valid &&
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

let shareDht = false;
let fullMagnet = "";
function displayMagnet() {
  if (!fullMagnet) return;
  const short = shareDht && elements["compact-magnet"].checked;
  const link = short ? fullMagnet.split("&")[0] : fullMagnet;
  elements["copy-magnet"].textContent = short ? "Copy short link" : "Copy full link";
  elements["magnet-link"].value = link;
  const trackerCount = new URL(link).searchParams.getAll("tr").length;
  elements["magnet-discovery"].textContent = trackerCount
    ? `Includes ${trackerCount} tracker${trackerCount === 1 ? "" : "s"}. Send the entire link.`
    : "DHT only. Both clients need DHT to discover peers over the internet.";
}
elements["compact-magnet"].addEventListener("change", () => {
  elements["copy-feedback"].textContent = "";
  displayMagnet();
});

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
  elements["peer-port"].textContent = snapshot.peer_port ? (adapter.value ? adapter.value + ":" : "") + snapshot.peer_port : "Unavailable";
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
  fullMagnet = snapshot.magnet;
  displayMagnet();
  elements["uploaded-value"].textContent = snapshot.uploaded_human;
  elements["speed-value"].textContent = snapshot.upload_speed;
  const ratio = Number(snapshot.ratio_percent) || 0;
  elements["ratio-value"].textContent = `${ratio.toFixed(1)}%`;
  elements["ratio-bar"].style.width = `${Math.min(ratio, 100)}%`;
  elements["ratio-bar"].classList.toggle("ratio-overflow", ratio > 100);
  const paused = snapshot.paused;
  elements["stop-share"].textContent = paused ? "Resume seeding" : "Stop seeding";
  elements["stop-share"].classList.toggle("button-resume", paused);
  elements["clear-share"].disabled = shareActionPending;
  elements["share-message"].textContent = snapshot.error || "";
  if (snapshot.peer_log_error) {
    elements["download-log-message"].textContent = snapshot.peer_log_error;
  }
  setStatus(snapshot.status_label, snapshot.error ? "error" : paused ? "paused" : checking ? "working" : "live");
}

function renderPeerDownloadLog(log) {
  peerDownloadLog = log;
  elements["download-log-count"].textContent =
    `${log.peers.length} IP${log.peers.length === 1 ? "" : "s"} · ${log.total_entries} upload${log.total_entries === 1 ? "" : "s"}`;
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
  if (!activeShare || shareActionPending || statusRequest) return;
  const request = invoke("get_share_status");
  statusRequest = request;
  try {
    const snapshot = await request;
    if (statusRequest === request) renderStatus(snapshot);
  } catch (error) {
    if (statusRequest !== request) return;
    elements["share-message"].textContent = String(error);
    setStatus("Status unavailable", "error");
  } finally {
    if (statusRequest === request) statusRequest = undefined;
  }
}

async function refreshPeerDownloadLog() {
  const list = elements["download-log-list"];
  if (logRequestPending || list.contains(document.activeElement)) return;
  logRequestPending = true;
  try {
    const log = await invoke("get_peer_download_log");
    if (!list.contains(document.activeElement)) renderPeerDownloadLog(log);
  } catch (error) {
    elements["download-log-message"].textContent = `Couldn't read the peer log: ${error}`;
  } finally {
    logRequestPending = false;
  }
}

async function chooseSource(directory) {
  try {
    const selection = await open({ directory, multiple: false });
    if (typeof selection !== "string") return;
    await selectSource(selection);
  } catch (error) {
    showMessage(`Couldn't open the picker: ${error}`, "error");
  }
}

async function selectSource(selection) {
  if (activeShare) {
    showMessage("Stop and clear the current share before choosing new content.", "error");
    return;
  }
  sourcePath = selection;
  sourceReady = false;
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
      sourceReady = sourceInfo.size_bytes > 0;
      if (!sourceReady) showMessage("Choose a non-empty file or folder.", "error");
      updateCreateButton();
    }
  } catch (error) {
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
    elements["content-card"].classList.toggle("is-drag-over", shareTabActive && !activeShare);
    return;
  }
  elements["content-card"].classList.remove("is-drag-over");
  if (type !== "drop" || !shareTabActive) return;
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
  if (elements["add-tracker"].disabled) return;
  const input = elements["tracker-input"].value.trim();
  if (!input) {
    showTrackerMessage("Paste a tracker URL or a .txt tracker-list link first.", "error");
    return;
  }
  elements["add-tracker"].disabled = true;
  try {
    const parsed = isTrackerListAddress(input)
      ? await invoke("fetch_tracker_list_command", { url: input })
      : await invoke("parse_tracker_list_command", { input });
    const added = appendTrackers(parsed);
    elements["tracker-input"].value = "";
    showTrackerMessage(
      added === 0
        ? "Those trackers are already in your list."
        : `Added ${added} tracker${added === 1 ? "" : "s"}${isTrackerListAddress(input) ? " from the list" : ""}.`,
      "success",
    );
  } catch (error) {
    showTrackerMessage(String(error), "error");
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
    showTrackerMessage(
      added ? `Added ${added} tracker${added === 1 ? "" : "s"}.` : "Those trackers are already in your list.",
      "success",
    );
  } catch (error) {
    showTrackerMessage(String(error), "error");
  } finally {
    elements["import-trackers"].disabled = false;
    elements["import-trackers"].textContent = "Fetch list";
  }
}

async function createShare() {
  if (elements["create-share"].disabled) return;
  activeShare = true;
  updateCreateButton();
  elements["copy-feedback"].textContent = "";
  elements["torrent-feedback"].textContent = "";
  elements["create-share"].querySelector("span").textContent = "Checking files…";
  showMessage("Checking and hashing your files on this device. Large folders can take a while.");
  setStatus("Preparing", "working");
  try {
    shareDht = elements["enable-dht"].checked;
    const snapshot = await invoke("create_share", {
      sourcePath,
      trackers: trackerUrls,
      bindIp: adapter.value || null,
      pieceLength: Number(elements["piece-length"].value),
      peerLimit: Number(elements["peer-limit"].value),
      uploadLimitKib: Number(elements["upload-limit"].value),
      dhtEnabled: elements["enable-dht"].checked,
      upnpEnabled: elements["enable-upnp"].checked,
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
    activeShare = false;
    setStatus("Not sharing", "idle");
    showMessage(String(error), "error");
  } finally {
    elements["create-share"].querySelector("span").textContent = "Create torrent & start seeding";
    updateCreateButton();
  }
}

async function changeShare(command) {
  if (shareActionPending) return;
  shareActionPending = true;
  statusRequest = undefined;
  elements["stop-share"].disabled = true;
  elements["clear-share"].disabled = true;
  try {
    const result = await invoke(command);
    if (command === "toggle_seeding") {
      renderStatus(result);
      return;
    }
    clearInterval(statusTimer);
    statusTimer = undefined;
    activeShare = false;
    elements["share-status"].hidden = true;
    elements["empty-state"].hidden = false;
    fullMagnet = "";
    elements["magnet-link"].value = "";
    setStatus("Not sharing", "idle");
    showMessage(
      result ? `The share was cleared. ${result}` : "The share was cleared.",
      result ? "error" : "success",
    );
    updateCreateButton();
  } catch (error) {
    elements["share-message"].textContent = String(error);
  } finally {
    shareActionPending = false;
    elements["stop-share"].disabled = false;
    elements["clear-share"].disabled = false;
  }
}

elements["pick-file"].addEventListener("click", () => chooseSource(false));
elements["pick-folder"].addEventListener("click", () => chooseSource(true));
elements["clear-selection"].addEventListener("click", () => {
  sourcePath = "";
  sourceReady = false;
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
elements["stop-share"].addEventListener("click", () => changeShare("toggle_seeding"));
elements["clear-share"].addEventListener("click", () => changeShare("clear_share"));
elements["copy-magnet"].addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(elements["magnet-link"].value);
    elements["copy-feedback"].textContent = "Full link copied";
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
    elements["torrent-feedback"].textContent = `Saved ${basename(outputPath)}`;
  } catch (error) {
    elements["share-message"].textContent = String(error);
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

for (const control of ["peer-limit", "upload-limit", "piece-length", "enable-dht", "enable-upnp", "tracker-list-url"]) {
  elements[control].addEventListener("change", () => {
    saveSettings();
    updateCreateButton();
  });
}
elements["network-acknowledgment"].addEventListener("change", updateCreateButton);
elements["upload-limit"].addEventListener("input", updateCreateButton);
void getCurrentWebview().onDragDropEvent(handleDropEvent).catch((error) => {
  showMessage(`File drag and drop is unavailable: ${error}`, "error");
});

elements["debug-mode"].addEventListener("change", async ({ target }) => {
  const note = elements["debug-path"];
  target.disabled = true;
  try {
    const path = await invoke("set_debug_mode", { enabled: target.checked });
    note.hidden = !path;
    note.textContent = path ? "Logging to " + path : "";
  } catch (error) {
    target.checked = !target.checked;
    note.hidden = false;
    note.textContent = String(error);
  } finally {
    target.disabled = false;
  }
});

restoreSettings();
void refreshAdapters();
renderTrackers();
updateCreateButton();
void refreshPeerDownloadLog();
setInterval(refreshPeerDownloadLog, 2000);

const rx = id => document.getElementById("rx-" + id);
let rxPending = false;
let rxTimer;
let rxParent = "";
function refreshReceiver() {
  const locked = receiving || rxPending;
  for (const control of ["source", "file", "folder", "ack"]) rx(control).disabled = locked;
  rx("start").disabled = locked || loadingAdapters || adapter.selectedOptions[0]?.disabled ||
    !rx("source").value.trim() || !rxParent || !rx("ack").checked;
  rx("network").textContent = "Network adapter: " + adapter.selectedOptions[0].textContent + " (Settings)";
  rx("pause").disabled = rx("stop").disabled = rxPending;
}
async function receive(action) {
  if (rxPending) return;
  clearTimeout(rxTimer);
  rxPending = true;
  if (action === "start") {
    receiving = true;
    rx("error").textContent = "";
    rx("state").textContent = "Starting";
    rx("stats").hidden = true;
    rx("empty").hidden = false;
  }
  updateCreateButton();
  refreshReceiver();
  try {
    const args = { action };
    if (action === "start") Object.assign(args, {
      source: rx("source").value.trim(), parent: rxParent,
      bindIp: adapter.value || null, acknowledged: rx("ack").checked,
    });
    const result = await invoke("receive_command", args);
    if (!result) {
      rx("state").textContent = "Stopped";
      receiving = false;
      return;
    }
    receiving = !result.complete;
    rx("empty").hidden = true;
    rx("stats").hidden = false;
    rx("state").textContent = result.complete ? "Complete" : result.paused ? "Paused" :
      result.metadata ? "Downloading" : "Requesting info";
    rx("name").textContent = result.name || "Waiting for metadata";
    rx("hash").textContent = result.prefix;
    rx("peers").textContent = result.peers;
    rx("done").textContent = formatBytes(result.done);
    rx("speed").textContent = formatBytes(result.speed) + "/s";
    rx("total").textContent = result.metadata ? formatBytes(result.total) : "Size unknown";
    rx("percent").textContent = (100 * result.progress).toFixed(1) + "%";
    rx("bar").style.width = rx("percent").textContent;
    rx("path").textContent = result.folder;
    rx("pause").textContent = result.paused ? "Resume" : "Pause";
  } catch (error) {
    receiving = false;
    rx("state").textContent = "Error";
    rx("error").textContent = String(error);
  } finally {
    rxPending = false;
    rx("actions").hidden = !receiving;
    if (!receiving) rx("ack").checked = false;
    updateCreateButton();
    refreshReceiver();
    if (receiving) rxTimer = setTimeout(() => receive("status"), 750);
  }
}
rx("source").oninput = refreshReceiver;
rx("ack").onchange = refreshReceiver;
rx("file").onclick = async () => {
  const file = await open({ multiple: false, filters: [{name:"Torrent",extensions:["torrent"]}] });
  if (file) rx("source").value = file;
  refreshReceiver();
};
rx("folder").onclick = async () => {
  const dir = await open({ directory: true, multiple: false });
  if (dir) rx("destination").textContent = rxParent = dir;
  refreshReceiver();
};
rx("copy").onclick = async () => navigator.clipboard.writeText(rx("path").textContent);
rx("start").onclick = () => receive("start");
rx("pause").onclick = () => receive("toggle");
rx("stop").onclick = () => receive("stop");
adapter.addEventListener("change", () => {
  rx("ack").checked = false;
  refreshReceiver();
});
document.getElementById("tab-receive").addEventListener("click", refreshReceiver);
refreshReceiver();

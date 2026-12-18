import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import "./style.css";

const DEFAULT_TRACKER_LIST =
  "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt";
const elements = Object.fromEntries(
  [
    "pick-file", "pick-folder", "selected-file", "selected-file-name", "selected-file-path",
    "clear-selection", "tracker-count", "tracker-input", "add-tracker", "tracker-list",
    "tracker-list-url", "import-trackers", "peer-limit", "upload-limit", "piece-length",
    "enable-dht", "network-acknowledgment", "create-share", "form-message", "status-pill",
    "empty-state", "share-status", "share-name", "magnet-link", "copy-magnet",
    "copy-feedback", "uploaded-value", "uploaded-unit", "speed-value", "ratio-value",
    "ratio-bar", "stop-share", "clear-share", "share-message",
  ].map((id) => [id, document.getElementById(id)]),
);

let sourcePath = "";
let trackerUrls = loadTrackers();
let activeShare = false;
let statusTimer;

function loadTrackers() {
  try {
    const saved = JSON.parse(localStorage.getItem("torrent-share.trackers") || "[]");
    return Array.isArray(saved) ? saved.filter((value) => typeof value === "string") : [];
  } catch {
    return [];
  }
}

function saveSettings() {
  localStorage.setItem("torrent-share.trackers", JSON.stringify(trackerUrls));
  localStorage.setItem("torrent-share.peerLimit", elements["peer-limit"].value);
  localStorage.setItem("torrent-share.uploadLimit", elements["upload-limit"].value);
  localStorage.setItem("torrent-share.pieceLength", elements["piece-length"].value);
  localStorage.setItem("torrent-share.dht", String(elements["enable-dht"].checked));
  localStorage.setItem("torrent-share.trackerListUrl", elements["tracker-list-url"].value);
}

function restoreSettings() {
  const peerLimit = localStorage.getItem("torrent-share.peerLimit");
  const uploadLimit = localStorage.getItem("torrent-share.uploadLimit");
  const pieceLength = localStorage.getItem("torrent-share.pieceLength");
  const dht = localStorage.getItem("torrent-share.dht");
  const listUrl = localStorage.getItem("torrent-share.trackerListUrl");
  if (peerLimit) elements["peer-limit"].value = peerLimit;
  if (uploadLimit !== null) elements["upload-limit"].value = uploadLimit;
  if (pieceLength) elements["piece-length"].value = pieceLength;
  if (dht === "true") elements["enable-dht"].checked = true;
  elements["tracker-list-url"].value = listUrl || DEFAULT_TRACKER_LIST;
}

function showMessage(message, kind = "info") {
  elements["form-message"].textContent = message;
  elements["form-message"].dataset.kind = kind;
}

function basename(path) {
  return path.split(/[\\/]/).filter(Boolean).at(-1) || path;
}

function renderTrackers() {
  elements["tracker-count"].textContent = `${trackerUrls.length} ${trackerUrls.length === 1 ? "tracker" : "trackers"}`;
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
  const discoveryAvailable = trackerUrls.length > 0 || elements["enable-dht"].checked;
  const allowed =
    sourcePath &&
    elements["network-acknowledgment"].checked &&
    discoveryAvailable &&
    !activeShare;
  elements["create-share"].disabled = !allowed;
}

async function chooseSource(directory) {
  try {
    const selection = await open({ directory, multiple: false });
    if (typeof selection !== "string") return;
    sourcePath = selection;
    elements["selected-file-name"].textContent = basename(selection);
    elements["selected-file-path"].textContent = selection;
    elements["selected-file"].hidden = false;
    showMessage("");
    updateCreateButton();
  } catch (error) {
    showMessage(`Couldn't open the picker: ${error}`, "error");
  }
}

async function addTrackers(input) {
  try {
    const parsed = await invoke("parse_tracker_list_command", { input });
    const known = new Set(trackerUrls);
    trackerUrls.push(...parsed.filter((tracker) => !known.has(tracker)));
    saveSettings();
    renderTrackers();
    updateCreateButton();
    elements["tracker-input"].value = "";
    showMessage(`${parsed.length} tracker${parsed.length === 1 ? "" : "s"} checked.`, "success");
  } catch (error) {
    showMessage(String(error), "error");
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

function renderStatus(snapshot) {
  elements["empty-state"].hidden = true;
  elements["share-status"].hidden = false;
  elements["share-name"].textContent = snapshot.name;
  elements["magnet-link"].value = snapshot.magnet;
  elements["uploaded-value"].textContent = snapshot.uploaded_human;
  elements["uploaded-unit"].textContent = `of ${snapshot.total_human} total`;
  elements["speed-value"].textContent = snapshot.upload_speed;
  const ratio = Number(snapshot.ratio_percent) || 0;
  elements["ratio-value"].textContent = `${ratio.toFixed(1)}%`;
  elements["ratio-bar"].style.width = `${Math.min(ratio, 100)}%`;
  elements["ratio-bar"].classList.toggle("ratio-overflow", ratio > 100);
  elements["stop-share"].textContent = snapshot.paused ? "Resume seeding" : "Stop seeding";
  elements["stop-share"].classList.toggle("button-primary", snapshot.paused);
  elements["stop-share"].classList.toggle("button-danger", !snapshot.paused);
  elements["clear-share"].disabled = !snapshot.paused;
  elements["share-message"].textContent = snapshot.error || "";
  setStatus(snapshot.status_label, snapshot.error ? "error" : snapshot.paused ? "paused" : "live");
}

async function refreshStatus() {
  if (!activeShare) return;
  try {
    renderStatus(await invoke("get_share_status"));
  } catch (error) {
    elements["share-message"].textContent = String(error);
    setStatus("Status unavailable", "error");
  }
}

async function createShare() {
  if (!sourcePath) return;
  activeShare = true;
  updateCreateButton();
  elements["create-share"].querySelector("span").textContent = "Hashing files locally…";
  elements["create-share"].disabled = true;
  showMessage("Creating the torrent and checking your files. Large folders can take a while.");
  setStatus("Preparing", "working");
  try {
    const snapshot = await invoke("create_share", {
      sourcePath,
      trackers: trackerUrls,
      pieceLength: Number(elements["piece-length"].value),
      peerLimit: Number(elements["peer-limit"].value),
      uploadLimitKib: Number(elements["upload-limit"].value),
      dhtEnabled: elements["enable-dht"].checked,
      networkAcknowledged: elements["network-acknowledgment"].checked,
    });
    renderStatus(snapshot);
    showMessage("Your torrent is ready. Copy the magnet link to share it.", "success");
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

async function toggleSeeding() {
  try {
    const snapshot = await invoke("toggle_seeding");
    renderStatus(snapshot);
  } catch (error) {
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
    showMessage(String(error), "error");
  }
}

elements["pick-file"].addEventListener("click", () => chooseSource(false));
elements["pick-folder"].addEventListener("click", () => chooseSource(true));
elements["clear-selection"].addEventListener("click", () => {
  sourcePath = "";
  elements["selected-file"].hidden = true;
  elements["network-acknowledgment"].checked = false;
  updateCreateButton();
});
elements["add-tracker"].addEventListener("click", () => addTrackers(elements["tracker-input"].value));
elements["tracker-input"].addEventListener("keydown", (event) => {
  if (event.key === "Enter") {
    event.preventDefault();
    addTrackers(elements["tracker-input"].value);
  }
});
elements["import-trackers"].addEventListener("click", async () => {
  elements["import-trackers"].disabled = true;
  elements["import-trackers"].textContent = "Fetching…";
  try {
    const imported = await invoke("fetch_tracker_list_command", { url: elements["tracker-list-url"].value });
    const known = new Set(trackerUrls);
    trackerUrls.push(...imported.filter((tracker) => !known.has(tracker)));
    saveSettings();
    renderTrackers();
    updateCreateButton();
    showMessage(`Imported ${imported.length} tracker${imported.length === 1 ? "" : "s"}.`, "success");
  } catch (error) {
    showMessage(String(error), "error");
  } finally {
    elements["import-trackers"].disabled = false;
    elements["import-trackers"].textContent = "Import list";
  }
});
elements["create-share"].addEventListener("click", createShare);
elements["stop-share"].addEventListener("click", toggleSeeding);
elements["clear-share"].addEventListener("click", clearShare);
elements["copy-magnet"].addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(elements["magnet-link"].value);
    elements["copy-feedback"].textContent = "Copied to clipboard";
  } catch {
    elements["magnet-link"].select();
    elements["copy-feedback"].textContent = "Link selected — copy it with Ctrl+C";
  }
});
for (const control of ["peer-limit", "upload-limit", "piece-length", "enable-dht", "tracker-list-url"]) {
  elements[control].addEventListener("change", () => {
    saveSettings();
    updateCreateButton();
  });
}
elements["network-acknowledgment"].addEventListener("change", updateCreateButton);

restoreSettings();
renderTrackers();
updateCreateButton();

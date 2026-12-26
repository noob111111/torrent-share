"""Portable companion for diagnosing the download side of a share."""
import json
import tempfile
import time
from pathlib import Path
import libtorrent as lt
import ipaddress


def parameters(source):
    if source.lower().startswith("magnet:?"):
        params = lt.parse_magnet_uri(source)
    else:
        path = Path(source)
        if path.suffix.lower() != ".torrent" or path.stat().st_size > 32 * 1024 * 1024:
            raise ValueError("Choose a .torrent file under 32 MiB or paste a magnet.")
        params = lt.add_torrent_params()
        params.ti = lt.torrent_info(path.read_bytes())
    params.flags &= ~(lt.torrent_flags.paused | lt.torrent_flags.auto_managed)
    params.flags |= lt.torrent_flags.override_web_seeds
    params.url_seeds = []
    params.http_seeds = []
    return params


class Transfer:
    def __init__(self, source, parent, debug_mask, describe_alert, address=None, local_test=False):
        self.describe_alert = describe_alert
        params = parameters(source)
        self.folder = Path(tempfile.mkdtemp(prefix="Torrent-Share-", dir=parent))
        self.log = self.folder / "receiver-log.txt"
        data = self.folder / "Files"
        data.mkdir()
        params.save_path = str(data)
        settings = dict(listen_interfaces="0.0.0.0:0,[::]:0",
                        announce_to_all_tiers=True, announce_to_all_trackers=True,
                        enable_lsd=False, enable_upnp=False, enable_natpmp=False,
                        alert_mask=debug_mask(True), alert_queue_size=4096)
        if address:
            address = str(ipaddress.IPv4Address(address))
            settings.update(listen_interfaces=address + ":0", outgoing_interfaces=address)
        if local_test:
            settings.update(listen_interfaces="127.0.0.1:0", enable_dht=False)
        self.session = lt.session(settings)
        self.handle = self.session.add_torrent(params)
        self.started = time.monotonic()
        self.retry = self.started + 45
        self.report = 0
        self.metadata = False
        self.prefix = str(self.handle.info_hashes().v1)[:10]
        self.write(dict(start="magnet" if not params.ti else "torrent",
                        hash_prefix=self.prefix, engine=lt.version))

    def write(self, event):
        with self.log.open("a", encoding="utf-8") as f:
            print(int(time.time()*1000), json.dumps(event), file=f)

    def tick(self):
        now = time.monotonic()
        seen = {}
        for alert in self.session.pop_alerts():
            try:
                item = self.describe_alert(alert)
            except Exception:
                item = {"event":type(alert).__name__}
            if not item or item["event"] in ("stats_alert", "dht_outgoing_get_peers_alert"):
                continue
            key = item.get("protocol", item["event"])
            seen[key] = seen.get(key, 0) + 1
            if seen[key] <= 10:
                self.write(item)
        s = self.handle.status()
        if s.errc.value():
            self.write(dict(error=s.errc.message()))
            raise RuntimeError(s.errc.message())
        if s.has_metadata and not self.metadata:
            self.metadata = True
            self.write(dict(metadata_received=True, size=s.total_wanted))
        if now >= self.report or s.is_seeding:
            self.session.post_dht_stats()
            self.write(dict(state=str(s.state), peers=s.num_peers, known=s.list_peers,
                            port=self.session.listen_port(), done=s.total_wanted_done,
                            payload=s.total_payload_download, failed=s.total_failed_bytes))
            self.report = now + 5
        if now >= self.retry and not s.num_peers and not s.is_seeding:
            self.handle.force_reannounce()
            self.handle.force_dht_announce()
            self.write(dict(discovery_retry=True))
            self.retry = now + 120
        return s

    def stop(self):
        self.handle.pause()
        self.session.remove_torrent(self.handle)
        self.session.pause()


def run_receiver(stream, options, debug_mask, describe_alert):
    task = Transfer(options["source"], options["parent"], debug_mask, describe_alert,
                    options.get("bind_ip"), options.get("local_test", False))
    try:
        for command in stream:
            if command.strip() == b"toggle":
                if task.handle.status().paused:
                    task.handle.resume()
                else:
                    task.handle.pause()
            status = task.tick()
            complete = status.is_seeding
            print(json.dumps(dict(folder=str(task.folder), prefix=task.prefix,
                name=status.name if status.has_metadata else "",
                metadata=status.has_metadata, complete=complete, paused=status.paused,
                progress=status.progress if status.has_metadata else 0,
                speed=status.download_payload_rate, peers=status.num_peers,
                done=status.total_wanted_done, total=status.total_wanted)), flush=True)
            if complete:
                return
    finally:
        task.stop()

"""Local libtorrent seeder. Commands and replies travel over private pipes."""
import json
import ipaddress
import socket
import sys
import re
from collections import Counter
from urllib.parse import urlsplit
import threading
import time

import libtorrent as lt


def log_uploads(handle, options, stopped, errors):
    logged = set()
    while not stopped.wait(0.01):
        for peer in handle.get_peer_info():
            ip, port = peer.ip
            if not peer.total_upload or peer.ip in logged:
                continue
            address = f"[{ip}]:{port}" if ":" in ip else f"{ip}:{port}"
            entry = dict(address=address, ip=ip, torrent_name=options["name"],
                         uploaded_bytes=peer.total_upload, timestamp_unix_ms=time.time_ns() // 1000000)
            try:
                with open(options["log"], "a", encoding="utf-8") as out:
                    out.write(json.dumps(entry) + "\n")
            except OSError as error:
                errors.append(str(error))
                return
            logged.add(peer.ip)


def tracker_host(url):
    try:
        parts = urlsplit(url)
        return f"{parts.scheme}://{parts.hostname}:{parts.port or 'default'}"
    except ValueError:
        return "invalid tracker"


def debug_mask(enabled):
    if not enabled:
        return 0
    category = lt.alert.category_t
    mask = 0
    for key in ("error", "peer", "port_mapping", "storage", "tracker", "connect",
                "status", "ip_block", "dht", "dht_operation", "peer_log", "upload",
                "incoming_request", "stats"):
        mask |= getattr(category, key + "_notification")
    return mask | category.performance_warning


def describe_alert(alert):
    kind = type(alert).__name__
    event = {"event": kind}
    if kind == "peer_log_alert":
        # Never dump raw peer messages, handshakes, paths or magnet links.
        message = alert.message()
        match = re.search(r" (<==|==>|<<<|>>>|\*\*\*) ([A-Z0-9_]+) \[", message)
        if not match:
            return None
        arrow, protocol = match.groups()
        if protocol not in {"UT_METADATA", "HANDSHAKE", "EXTENDED_HANDSHAKE", "REQUEST",
                            "REJECT_REQUEST", "PIECE", "CHOKE", "UNCHOKE", "INTERESTED",
                            "NOT_INTERESTED", "BITFIELD", "HAVE_ALL", "DISCONNECT", "CANCEL",
                            "FILE_ASYNC_READ", "FILE_ASYNC_READ_COMPLETE", "UT_HOLEPUNCH"}:
            return None
        event["direction"] = "in" if "<" in arrow else "out" if ">" in arrow else "local"
        event["protocol"] = protocol
        if protocol == "EXTENDED_HANDSHAKE":
            event["ut_metadata"] = "ut_metadata" in message
        if protocol == "UT_METADATA":
            code = re.search(r"type: (\d+)", message)
            if code:
                event["metadata"] = {"0": "request", "1": "data", "2": "reject"}.get(code[1], "unknown")
        for key, value in re.findall(r"\b(piece|s|l): (\d+)", message):
            event[key] = int(value)
    if kind == "dht_stats_alert":
        event["nodes"] = sum(b["num_nodes"] for b in alert.routing_table)
        event["active_requests"] = len(alert.active_requests)
    for field in ("endpoint", "local_endpoint", "ip", "socket_type", "address", "port",
                  "external_address", "external_port", "map_transport", "map_protocol",
                  "mapping", "num_peers", "status_code", "times_in_row", "reason",
                  "op", "piece_index", "block_index", "state", "prev_state"):
        if hasattr(alert, field):
            value = getattr(alert, field)
            event[field] = str(value() if callable(value) else value)[:120]
    if hasattr(alert, "tracker_url"):
        event["tracker"] = tracker_host(alert.tracker_url())
    if hasattr(alert, "error"):
        error = alert.error
        if hasattr(error, "value"):
            event["error"] = [error.value(), error.message()]
    return event


def diagnostics(session, handle, status, info, peers, heartbeat):
    events = []
    counts = Counter()
    sampled = Counter()
    for alert in session.pop_alerts():
        kind = type(alert).__name__
        counts[kind] += 1
        if kind != "peer_log_alert" and counts[kind] > 32:
            continue
        try:
            event = describe_alert(alert)
            if event:
                group = event.get("protocol", kind)
                sampled[group] += 1
                if sampled[group] <= 24 and (len(events) < 180 or group == "UT_METADATA"):
                    events.append(event)
        except Exception as error:
            events.append(dict(event=kind, detail_unavailable=type(error).__name__))
    if counts:
        events.append(dict(alert_counts=counts, sampled_events=sampled))
    if heartbeat:
        if session.is_dht_running():
            session.post_dht_stats()
        keys = ("state paused is_seeding has_metadata num_pieces num_peers num_seeds "
                "list_peers list_seeds connect_candidates num_connections num_uploads "
                "has_incoming announcing_to_trackers announcing_to_dht announcing_to_lsd "
                "next_announce total_done total_failed_bytes total_payload_upload "
                "total_upload upload_payload_rate upload_rate up_bandwidth_queue").split()
        events.append(dict(event="heartbeat", engine=lt.version, port=session.listen_port(),
            listen_interfaces=session.get_settings()["listen_interfaces"],
            outgoing_interfaces=session.get_settings()["outgoing_interfaces"],
            listening=session.is_listening(), dht=session.is_dht_running(),
            piece_length=info.piece_length(), files=info.num_files(),
            trackers=[tracker_host(t["url"]) for t in handle.trackers()],
            status={key: str(getattr(status, key, "?")) for key in keys},
            error=status.errc.message() if status.errc.value() else None))
        for peer in peers[:100]:
            flags = [key for key in ("connecting", "handshake", "supports_extensions",
                     "remote_interested", "choked", "snubbed", "seed", "outgoing_connection",
                     "holepunched") if peer.flags & getattr(lt.peer_info, key, 0)]
            sources = [key for key in ("tracker", "dht", "pex", "lsd", "resume_data")
                       if peer.source & getattr(lt.peer_info, key, 0)]
            events.append(dict(event="peer", ip=peer.ip, flags=flags, sources=sources,
                rtt=peer.rtt, uploaded=peer.total_upload, speed=peer.payload_up_speed,
                queue=peer.upload_queue_length, disk=peer.pending_disk_bytes,
                failures=peer.failcount, progress=peer.progress))
    return events


def run():
    stream = sys.stdin.buffer
    options = json.loads(stream.readline())
    if options.get("receive"):
        from receive import run_receiver
        return run_receiver(stream, options, debug_mask, describe_alert)
    info = lt.torrent_info(stream.read(options["length"]))
    port = options["port"]
    debug = options.get("debug", False)
    next_report = 0
    address = options.get("bind_ip")
    if address:
        address = str(ipaddress.IPv4Address(address))
        # Check the address again after potentially slow file hashing.
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
            probe.bind((address, 0))
    session = lt.session({
        "alert_mask": debug_mask(debug),
        "alert_queue_size": 4096,
        "listen_interfaces": f"{address}:{port}" if address else f"0.0.0.0:{port},[::]:{port}",
        "outgoing_interfaces": address or "",
        "enable_dht": options["dht"],
        "enable_lsd": True,
        "enable_upnp": options["mapping"],
        "enable_natpmp": options["mapping"],
        "announce_to_all_trackers": True,
        "announce_to_all_tiers": True,
    })
    if address:
        for _ in range(100):
            if session.is_listening() and session.listen_port():
                break
            time.sleep(0.05)
        else:
            raise RuntimeError(f"Cannot listen on {address}. Refresh the network adapter list.")
    params = lt.add_torrent_params()
    params.ti = info
    params.save_path = options["parent"]
    params.flags |= lt.torrent_flags.seed_mode | lt.torrent_flags.upload_mode
    params.flags &= ~(lt.torrent_flags.auto_managed | lt.torrent_flags.paused)
    params.max_connections = options["peers"]
    params.upload_limit = options["limit"] or -1
    handle = session.add_torrent(params)
    stopped = threading.Event()
    errors = []
    logger = threading.Thread(target=log_uploads, args=(handle, options, stopped, errors))
    logger.start()
    try:
        for command in stream:
            if command.strip() in (b"debug_on", b"debug_off"):
                debug = command.strip() == b"debug_on"
                session.apply_settings({"alert_mask": debug_mask(debug)})
                session.pop_alerts()
                next_report = 0
            if command.strip() == b"toggle":
                if handle.status().paused:
                    handle.resume()
                    handle.force_reannounce()
                else:
                    handle.pause()
            status = handle.status()
            peers = []
            current = handle.get_peer_info()
            details = []
            if debug:
                try:
                    now = time.monotonic()
                    details = diagnostics(session, handle, status, info, current, now >= next_report)
                    if now >= next_report:
                        next_report = now + 5
                except Exception as error:
                    details = [{"diagnostic_error": type(error).__name__}]
            for peer in current:
                ip, port = peer.ip
                address = f"[{ip}]:{port}" if ":" in ip else f"{ip}:{port}"
                peers.append([address, peer.total_upload])
            print(json.dumps(dict(debug=details, port=session.listen_port(), paused=status.paused,
                seeding=status.is_seeding, uploaded=status.all_time_upload,
                speed=status.upload_payload_rate, peers=peers, progress=status.progress,
                error=status.errc.message() if status.errc.value() else None,
                log_error=errors[0] if errors else None)), flush=True)
    finally:
        stopped.set()
        logger.join()
        session.remove_torrent(handle)
        session.pause()


if __name__ == "__main__":
    try:
        run()
    except Exception as error:
        print(json.dumps({"failure": str(error)}), flush=True)

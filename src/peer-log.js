function clean(value) {
  return typeof value === "string" ? value.trim() : "";
}

export function groupPeerRows(peers, annotations) {
  const grouped = new Map();
  for (const peer of peers) {
    const ip = clean(peer.ip);
    if (!ip) continue;
    const annotation = annotations[ip] || {};
    const group = clean(annotation.group);
    const key = group.toLocaleLowerCase();
    if (!grouped.has(key)) grouped.set(key, { name: group, peers: [] });
    grouped.get(key).peers.push({
      ...peer,
      ip,
      name: clean(annotation.name),
      group,
    });
  }
  return [...grouped.values()]
    .map((group) => ({
      ...group,
      peers: group.peers.sort((left, right) => left.ip.localeCompare(right.ip)),
    }))
    .sort((left, right) => {
      if (!left.name) return 1;
      if (!right.name) return -1;
      return left.name.localeCompare(right.name);
    });
}

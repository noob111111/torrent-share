import assert from "node:assert/strict";
import test from "node:test";
import { groupPeerRows } from "../src/peer-log.js";

test("groups different IPs together and keeps their editable names", () => {
  const groups = groupPeerRows(
    [
      { ip: "198.51.100.8", record_count: 2 },
      { ip: "203.0.113.4", record_count: 1 },
    ],
    {
      "198.51.100.8": { name: "Alex's laptop", group: "Alex" },
      "203.0.113.4": { name: "Alex's phone", group: "Alex" },
    },
  );

  assert.equal(groups.length, 1);
  assert.equal(groups[0].name, "Alex");
  assert.deepEqual(
    groups[0].peers.map((peer) => [peer.ip, peer.name]),
    [
      ["198.51.100.8", "Alex's laptop"],
      ["203.0.113.4", "Alex's phone"],
    ],
  );
});

test("normalizes group names and keeps ungrouped IPs separate", () => {
  const groups = groupPeerRows(
    [
      { ip: "203.0.113.5" },
      { ip: "203.0.113.6" },
      { ip: "203.0.113.7" },
    ],
    {
      "203.0.113.5": { group: "Friends" },
      "203.0.113.6": { group: "friends" },
    },
  );

  assert.equal(groups.length, 2);
  assert.equal(groups[0].peers.length, 2);
  assert.equal(groups[1].name, "");
  assert.equal(groups[1].peers[0].ip, "203.0.113.7");
});

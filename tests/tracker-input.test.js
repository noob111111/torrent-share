import assert from "node:assert/strict";
import test from "node:test";
import { isTrackerListAddress } from "../src/tracker-input.js";

test("recognizes the default plain-text tracker list address", () => {
  assert.equal(
    isTrackerListAddress("https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt"),
    true,
  );
});

test("does not mistake an announce URL or an insecure list URL for a text list", () => {
  assert.equal(isTrackerListAddress("https://tracker.example/announce"), false);
  assert.equal(isTrackerListAddress("http://tracker.example/trackers.txt"), false);
});

test("recognizes .txt lists with query strings and rejects malformed input", () => {
  assert.equal(isTrackerListAddress("https://example.org/list.txt?raw=1"), true);
  assert.equal(isTrackerListAddress("not a URL"), false);
});

import assert from "node:assert/strict";
import { freshness } from "../../web/freshness.js";

const zero = Object.freeze({
  age_ms: 0, flags: 0, dose_msv: 0, doserate_usvh: 0,
  pulses_2s: 0, cps: 0, battery: null, temp_c: -12
});
const status = Object.freeze({
  bound: true, sample_matches: true, ble_connected: true,
  ble_stale: false, ble_last_rec: zero
});

function hidden(overrides, state, ageMs, elapsed = 0, reachable = true) {
  assert.deepEqual(freshness({ ...status, ...overrides }, elapsed, reachable),
    { state, ageMs, sample: null });
}

assert.deepEqual(freshness(status, 0, true), { state: "live", ageMs: 0, sample: zero });
assert.equal(freshness(status, 0, true).sample, zero);
assert.deepEqual(freshness(null, 0, false), { state: "offline", ageMs: null, sample: null });
hidden({}, "offline", 7000, 7000, false);
hidden({ bound: false }, "offline", null, 1, false);
hidden({ bound: false, ble_connected: false }, "unbound", null);
hidden({ ble_connected: false, ble_stale: true }, "missing", 42, 42);
hidden({ ble_connected: false, ble_last_rec: null }, "missing", null);
hidden({ ble_last_rec: null, ble_stale: true }, "waiting", null);
hidden({ sample_matches: false }, "waiting", null);
hidden({ sample_matches: false, ble_connected: false }, "missing", null);
hidden({ sample_matches: undefined }, "waiting", null);
hidden({ ble_stale: true }, "stale", 0);

const rec = Object.freeze({
  ...zero, age_ms: 5750, flags: 255, pulses_2s: 65535, cps: 32767.5,
  battery: 100, temp_c: 127, dose_msv: 0.125, doserate_usvh: 0.5
});
const delayed = { ...status, ble_last_rec: rec };
assert.deepEqual(freshness(delayed, 249.5, true), { state: "live", ageMs: 5999.5, sample: rec });
hidden(delayed, "stale", 6000, 250);
hidden(delayed, "stale", 6500, 750);
hidden(delayed, "offline", 6000, 250, false);
hidden({ ...delayed, sample_matches: false }, "waiting", null, 250);
hidden({ ble_last_rec: { ...zero, age_ms: 6000 } }, "stale", 6000);
assert.equal(freshness({ ...status, ble_last_rec: { ...zero, temp_c: -128, battery: 0 } },
  0, true).state, "live");

for (const bad of [-1, NaN, Infinity, -Infinity, null, undefined, "0", false, 2 ** 53]) {
  hidden({ ble_last_rec: { ...zero, age_ms: bad } }, "stale", null);
  assert.deepEqual(freshness(status, bad, true), { state: "stale", ageMs: null, sample: null });
}
hidden({ ble_last_rec: { ...zero, age_ms: 0.5 } }, "stale", null);
hidden({ ble_last_rec: { ...zero, age_ms: Number.MAX_SAFE_INTEGER } }, "stale", null, 1);

for (const [key, invalid] of Object.entries({
  flags: [-1, 256, 1.5], pulses_2s: [-1, 65536, 0.5],
  temp_c: [-129, 128, -0.5], battery: [-1, 101, 10.5],
  dose_msv: [-1, null], doserate_usvh: [-1, null], cps: [-1, null]
})) {
  for (const value of [...invalid, undefined, NaN, Infinity, "0", false]) {
    const result = freshness({ ...status, ble_last_rec: { ...zero, [key]: value } }, 0, true);
    assert.notEqual(result.state, "live", key);
    assert.equal(result.sample, null, key);
  }
}

for (const key of ["bound", "sample_matches", "ble_connected", "ble_stale"]) {
  for (const value of [undefined, null, 0, 1, "true", "false"]) {
    assert.equal(freshness({ ...status, [key]: value }, 0, true).sample, null, key);
  }
}
for (const value of [undefined, null, 1, "true"]) {
  assert.deepEqual(freshness(status, 0, value), { state: "offline", ageMs: 0, sample: null });
}

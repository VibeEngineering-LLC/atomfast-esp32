import assert from "node:assert/strict";
import { startBody } from "../src/measure_form.js";

const defaults = {
  mode: "single", start_mode: "now", stop_mode: "time",
  lost_max: "2", t_s: "600"
};
const make = fields => new URLSearchParams({ ...defaults, ...fields });
const read = fields => startBody(make(fields));
function reject(fields) {
  assert.throws(() => read(fields), e => e instanceof Error && /[а-яё]/i.test(e.message));
}

const single = {
  n: 1, endless: false, pause_s: 0, retry_invalid: false, lost_max: 2,
  start_mode: "now", stop_mode: "time", t_s: 600
};
assert.deepEqual(read({
  endless: "on", n: "-1", pause_s: "bad", start_at: "?", delay_s: "0",
  eps_pct: "0", t_min_s: "", t_max_s: ""
}), single);
const form = new FormData();
for (const [key, value] of make({retry_invalid: "on"})) form.append(key, value);
assert.deepEqual(startBody(form), {...single, retry_invalid: true});
form.append("lost_max", "2");
assert.throws(() => startBody(form), /поле/);

const series = { mode: "series", n: "1000", pause_s: "3600000" };
assert.deepEqual(read({...series, lost_max: "60", t_s: "3600000"}), {
  ...single, n: 1000, pause_s: 3600000, lost_max: 60, t_s: 3600000
});
assert.deepEqual(read({...series, endless: "on", n: "?", pause_s: "0", t_s: "10"}), {
  ...single, n: 0, endless: true, t_s: 10
});
const delay = { start_mode: "delay", delay_s: "604800" };
const sigma = { stop_mode: "sigma", eps_pct: "1.15", t_min_s: "1", t_max_s: "3600000" };
assert.deepEqual(read({...delay, ...sigma, start_at: "?", t_s: "?"}), {
  n: 1, endless: false, pause_s: 0, retry_invalid: false, lost_max: 2,
  start_mode: "delay", delay_s: 604800, stop_mode: "sigma",
  eps_pct: 1.15, t_min_s: 1, t_max_s: 3600000
});
for (const eps_pct of ["0.10", "50"]) {
  assert.equal(read({...series, ...sigma, n: "1", eps_pct}).eps_pct, Number(eps_pct));
}
for (const fields of [
  {mode: "other"}, {start_mode: "history"}, {stop_mode: "manual"},
  {...series, n: "0"}, {...series, n: "1001"}, {...series, pause_s: "3600001"},
  {...series, endless: "yes"}, {retry_invalid: "false"}, {lost_max: "61"},
  {...delay, delay_s: "0"}, {...delay, delay_s: "604801"},
  {...sigma, t_min_s: "0"}, {...sigma, t_min_s: "10", t_max_s: "9"},
  {...sigma, t_max_s: "3600001"}, {...sigma, eps_pct: "0.09"},
  {...sigma, eps_pct: "50.01"}, {...sigma, eps_pct: "1.111"}
]) reject(fields);
for (const t_s of ["", " 10", "10.0", "1e2", "0x10", "9", "3600001"]) reject({t_s});

const tz = process.env.TZ;
try {
  process.env.TZ = "America/New_York";
  const at = start_at => ({start_mode: "at", start_at, delay_s: "?"});
  assert.equal(read(at("2024-02-29T12:00")).start_at, Date.UTC(2024, 1, 29, 17) / 1000);
  assert.equal(read(at("2024-07-01T12:00:17")).start_at, Date.UTC(2024, 6, 1, 16, 0, 17) / 1000);
  for (const s of ["2023-02-29T12:00", "2024-03-10T02:30", "2024-11-03T01:15:00",
    "2024-11-03T24:00", "2024-01-01T00:00Z", "2024-01-01T00:00:00.1", ""]) reject(at(s));
  process.env.TZ = "Australia/Lord_Howe";
  reject(at("2024-04-07T01:45"));
  process.env.TZ = "UTC";
  assert.equal(read(at("2106-02-07T06:28:15")).start_at, 4294967295);
  reject(at("2106-02-07T06:28:16"));
  reject(at("1970-01-01T00:00:00"));
} finally {
  if (tz === undefined) delete process.env.TZ;
  else process.env.TZ = tz;
}

assert.equal(read({...sigma,...series}).n,1000);
assert.equal(read({...sigma,...series,endless:"on"}).n,0);

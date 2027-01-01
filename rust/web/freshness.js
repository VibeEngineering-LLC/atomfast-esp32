function integer(value, min, max) {
  return Number.isInteger(value) && value >= min && value <= max;
}

function nonnegative(value) {
  return Number.isFinite(value) && value >= 0;
}

function validSample(r) {
  return integer(r.flags, 0, 255) &&
    nonnegative(r.dose_msv) && nonnegative(r.doserate_usvh) &&
    integer(r.pulses_2s, 0, 65535) && nonnegative(r.cps) &&
    (r.battery === null || integer(r.battery, 0, 100)) &&
    integer(r.temp_c, -128, 127);
}

export function freshness(status, elapsedMs, reachable) {
  const record = status?.bound === true && status.sample_matches === true
    ? status.ble_last_rec : null;
  const age = integer(record?.age_ms, 0, Number.MAX_SAFE_INTEGER) && nonnegative(elapsedMs)
    ? record.age_ms + elapsedMs : null;
  const ageMs = age !== null && age <= Number.MAX_SAFE_INTEGER ? age : null;

  let state;
  if (reachable !== true) state = "offline";
  else if (status?.bound === false) state = "unbound";
  else if (status?.bound !== true) state = "waiting";
  else if (status.ble_connected === false) state = "missing";
  else if (status.ble_connected !== true || !record || !validSample(record)) state = "waiting";
  else if (status.ble_stale !== false || ageMs === null || ageMs >= 6000) state = "stale";
  else state = "live";

  return { state, ageMs, sample: state === "live" ? record : null };
}

function check(ok, message) {
  if (!ok) throw new Error(message);
}

function calendar(value) {
  const error = "Проверьте местную дату и время запуска";
  check(/^\d{4}-\d\d-\d\dT\d\d:\d\d(:\d\d)?$/.test(value), error);
  if (value.length === 16) value += ":00";
  const t = Date.parse(value);
  check(t >= 1000 && t <= 4294967295000, error);
  function local(ms) {
    const d = new Date(ms);
    return Date.UTC(d.getFullYear(), d.getMonth(), d.getDate(),
      d.getHours(), d.getMinutes(), d.getSeconds());
  }
  const wall = local(t);
  check(new Date(wall).toISOString().slice(0, 19) === value, error);
  for (const delta of [-86400000, 86400000]) {
    const other = t + delta + wall - local(t + delta);
    check(other === t || local(other) !== wall,
      "При переводе часов это время встречается дважды");
  }
  return t / 1000;
}

export function startBody(data) {
  function get(key) {
    const v = data.get(key);
    check((v === null || typeof v === "string") && (!data.getAll || data.getAll(key).length <= 1),
      "Проверьте поле " + key);
    return v;
  }
  function flag(key) {
    const v = get(key);
    check(v === null || v === "on", "Проверьте поле " + key);
    return v === "on";
  }
  function num(key, min, max) {
    const v = get(key);
    const syntax = key === "eps_pct" ? /^\d+(\.\d+)?$/ : /^\d+$/;
    const n = Number(v);
    check(syntax.test(v) && n >= min && n <= max,
      key + " должно быть от " + min + " до " + max);
    return n;
  }
  const mode = get("mode"), start_mode = get("start_mode"), stop_mode = get("stop_mode");
  check(mode === "single" || mode === "series", "Выберите вид замера");
  const series = mode === "series";
  const endless = series && flag("endless");
  const n = !series ? 1 : endless ? 0 : num("n", 1, 1000);
  const max = 3600000;
  const body = {
    n, endless, start_mode, stop_mode,
    pause_s: series ? num("pause_s", 0, max) : 0,
    retry_invalid: flag("retry_invalid"),
    lost_max: num("lost_max", 0, 60)
  };
  if (start_mode === "delay") body.delay_s = num("delay_s", 1, 604800);
  else if (start_mode === "at") body.start_at = calendar(get("start_at"));
  else check(start_mode === "now", "Выберите способ запуска");

  if (stop_mode === "time") body.t_s = num("t_s", 10, max);
  else {
    check(stop_mode === "sigma", "Выберите условие остановки");
    const eps = num("eps_pct", 0.1, 50);
    check(Math.abs(eps * 100 - Math.round(eps * 100)) <= 1e-6,
      "Задайте погрешность с точностью до сотых процента");
    body.eps_pct = eps;
    body.t_min_s = num("t_min_s", 1, max);
    body.t_max_s = num("t_max_s", body.t_min_s, max);
  }
  return body;
}

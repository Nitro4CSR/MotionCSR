/* Motion CSR web demo: a stand-in for the server, inside the browser.
   It answers the web UI's /api calls from demo-data.json: eight cars, each with one recorded
   quarter-mile optimization (progress log, result), and sims/<car>.json: one Tweakers Paradise
   simulation per car.
   Nothing is simulated here. Every run replays its car's recording at a few seconds' length and
   scales the times and speeds by a random factor of up to ±2.5 %, with small random changes to
   the tune and launch numbers, so the results look alive but are made up.
   Runs are kept in this browser (localStorage) so a reload shows them again. */
(() => {
  "use strict";
  const realFetch = window.fetch.bind(window);
  const DATA = realFetch("demo-data.json").then(r => r.json());
  const KEY = "csr2demo.jobs";
  const sleep = ms => new Promise(r => setTimeout(r, ms));

  /* old theme-preview links (#hazard-green-light) still open that theme */
  const m = location.hash.match(/^#([a-z]+(?:-[a-z]+)*)-(light|dark)$/);
  if (m) {
    try { localStorage.setItem("csr2.preset", JSON.stringify(m[1])); localStorage.setItem("csr2.mode", JSON.stringify(m[2])); } catch (e) {}
    history.replaceState(null, "", location.pathname + location.search);
  }

  /* seeded random numbers, so a stored run gives the same result after a reload */
  function rng(seed) {
    let a = seed >>> 0;
    return () => { a = (a + 0x6D2B79F5) >>> 0; let t = a; t = Math.imul(t ^ (t >>> 15), t | 1); t ^= t + Math.imul(t ^ (t >>> 7), t | 61); return ((t ^ (t >>> 14)) >>> 0) / 4294967296; };
  }
  const clamp = (v, a, b) => Math.max(a, Math.min(b, v));
  const r3 = v => Math.round(v * 1000) / 1000;

  /* ---- runs ---- */
  let jobs = [];
  try { jobs = JSON.parse(localStorage.getItem(KEY) || "[]"); } catch (e) { jobs = []; }
  const save = () => { try { localStorage.setItem(KEY, JSON.stringify(jobs.slice(0, 25))); } catch (e) {} };
  const nextId = () => jobs.reduce((m, j) => Math.max(m, j.id), 0) + 1;
  const now = () => Date.now() / 1000;

  const GOAL = {
    quarter_mile: ["race", "quarter_time", "s"], half_mile: ["dyno", "half_time", "s"],
    zero_to_60: ["race", "t_0_60_mph", "s"], zero_to_100: ["race", "t_0_100_mph", "s"],
    quarter_speed_trap: ["race", "quarter_mph", "mph"], half_speed_trap: ["dyno", "half_mph", "mph"],
  };
  const goalOf = g => GOAL[g] || GOAL.quarter_mile;

  /* the factor that turns a recorded quarter-mile value (or "best so far") into this run's goal */
  function goalBase(tpl, goal) { const [part, key] = goalOf(goal); return tpl.result.report[part][key]; }

  function scaleRace(o, k) {
    for (const key of Object.keys(o)) {
      if (typeof o[key] !== "number") continue;
      if (/^t_|_time$/.test(key)) o[key] = r3(o[key] * k);
      else if (/_(mph|kph)$/.test(key)) o[key] = r3(o[key] / k);
    }
  }

  function jitterTune(res, rand) {
    const t = res.report.tune; if (!t) return;
    if (t.final_drive_tunable && typeof t.final_drive === "number") {
      t.final_drive = Math.round(clamp(t.final_drive + (rand() - 0.5) * 0.6, 2, 5) * 100) / 100; res.tune[0] = t.final_drive;
    }
    if (t.nitrous_tunable && typeof t.nitrous_value === "number") {
      const v = Math.round(clamp(t.nitrous_value + (rand() - 0.5) * 0.3, 0, 1) * 100) / 100, pct = (v - 0.5) * 100;
      Object.assign(t, { nitrous_value: v, nitrous_slider: Math.round(v * 100), nitrous_power_pct: pct, nitrous_duration_pct: -pct,
        nitrous_hp: Math.round(t.nitrous_base_hp * (1 + pct / 100) * 10) / 10, nitrous_seconds: Math.round(t.nitrous_base_seconds * (1 - pct / 100) * 100) / 100 });
      res.tune[1] = v;
    }
    if (t.tyre_pressure_tunable && typeof t.tyre_pressure_slider === "number") {
      const s = Math.round(clamp(t.tyre_pressure_slider + (rand() - 0.5) * 12, 0, 100));
      Object.assign(t, { tyre_pressure_slider: s, tyre_acceleration: s, tyre_grip: 100 - s, tyre_pressure_value: s / 100 }); res.tune[2] = s / 100;
    }
  }

  function jitterRpm(o, rand) {
    if (!o || typeof o !== "object") return;
    for (const key of Object.keys(o)) {
      const v = o[key];
      if (typeof v === "number" && /rpm/i.test(key) && v > 1500) o[key] = Math.round(v * (1 + (rand() - 0.5) * 0.04));
      else if (v && typeof v === "object") jitterRpm(v, rand);
    }
  }

  function makeResult(d, job) {
    const tpl = d.runs[job.car], rand = rng(job.seed), res = structuredClone(tpl.result);
    const [, , unit] = goalOf(job.request.goal), base = goalBase(tpl, job.request.goal);
    const v = unit === "mph" ? base / job.k : base * job.k;
    scaleRace(res.report.race, job.k); if (res.report.dyno) scaleRace(res.report.dyno, job.k);
    jitterTune(res, rand);
    jitterRpm(res.report.launch, rand); jitterRpm(res.report.shifts, rand); jitterRpm(res.report.nitrous, rand);
    Object.assign(res, {
      goal: job.request.goal, result_unit: unit, display: r3(v), value: unit === "mph" ? -v : v, start_value: unit === "mph" ? -v : v,
      sec: Math.round(job.dur * 10) / 10, race_type: job.request.race_type || res.race_type, request: { ...job.request, id: "request" },
      proof_status: "demo: a recorded sample run with made-up variations, not a real optimization",
    });
    return res;
  }

  /* the recorded progress, squeezed into this run's length */
  function progress(d, job, t) {
    const tpl = d.runs[job.car], total = tpl.seq[tpl.seq.length - 1]._t || 1, f = t / job.dur * total;
    const events = [], scale = goalBase(tpl, job.request.goal) / tpl.result.report.race.quarter_time;
    const [, , unit] = goalOf(job.request.goal);
    let best = null;
    for (const p of tpl.seq) {
      if (p._t > f) break;
      events.push(...(p.events || []));
      if (p.best) {
        const q = Math.abs(p.best.value) * scale, val = unit === "mph" ? -(q / job.k) : q * job.k;
        best = { ...p.best, value: val };
      }
    }
    return { events, best };
  }

  function state(job) {
    if (job.state === "cancelled" || job.state === "done") return job.state;
    const t = now() - job.start;
    if (t < 0) return "queued";
    return t >= job.dur ? "done" : "running";
  }
  /* runs one after another, like the real queue */
  function schedule(job) {
    const busyUntil = jobs.filter(j => j !== job && (state(j) === "running" || state(j) === "queued")).reduce((m, j) => Math.max(m, j.start + j.dur), now());
    job.start = busyUntil;
  }
  function summary(d, j) {
    const s = state(j), q = s === "queued" ? jobs.filter(x => state(x) === "queued" && x.start < j.start).length : null;
    return { car: j.car, created: j.created, display: s === "done" ? makeResult(d, j).display : null, elapsed: s === "running" ? now() - j.start : s === "done" ? j.dur : 0,
      error: null, goal: j.request.goal, id: j.id, queue_position: q, source: "this browser (demo)", state: s };
  }

  function newJob(d, request) {
    const job = { id: nextId(), car: request.car, request, created: Math.floor(now()), seed: Math.floor(Math.random() * 2 ** 32),
      k: 1 + (Math.random() - 0.5) * 0.05, dur: 3.5 + Math.random() * 5, state: "pending" };
    schedule(job); jobs.unshift(job); save(); return job;
  }

  /* the first visit opens with a finished run, as the app does after its first optimization */
  async function seed() {
    if (localStorage.getItem("csr2demo.seeded")) return;
    const d = await DATA; localStorage.setItem("csr2demo.seeded", "1");
    if (jobs.length || !d.runs[d.first]) return;
    const job = newJob(d, { ...d.runs[d.first].seq[0].request });
    job.start = now() - job.dur - 30; job.created = Math.floor(job.start); save();
    try { localStorage.setItem("csr2.car", JSON.stringify(d.first)); localStorage.setItem("csr2.last_job", JSON.stringify(job.id)); } catch (e) {}
  }
  const seeded = seed();

  /* Tweakers Paradise: each car's recorded simulation, loaded when first needed */
  const SIMS = {};
  const sim = car => SIMS[car] || (SIMS[car] = realFetch(`sims/${car}.json`).then(r => r.json()));

  /* ---- the API ---- */
  async function route(method, path, q, body) {
    const d = await DATA; await seeded;
    let mm;
    if (path === "/api/status") return [200, d.status];
    if (path === "/api/theme") return [200, d.theme];
    if (path === "/api/cars") return [200, d.cars];
    if (path === "/api/assets") return [200, { running: false, progress: [], last: { summary: "Demo: game data updates are off", errors: [] } }];
    if (path === "/api/assets/refresh") return [200, { ok: true }];
    if (path === "/api/data_mode") {
      // the game-data stages in use (2026-12-21: any non-empty set of upcoming, current, fallback)
      const order = ["upcoming", "current", "fallback"];
      const asked = body && Array.isArray(body.stages) ? body.stages : String((body && body.mode) || "").split(/[+,]/);
      const stages = order.filter(x => asked.includes(x) || (x !== "upcoming" && asked.includes("both")));
      if (!stages.length) return [400, { error: "stages must be a non-empty list of \"upcoming\", \"current\" and \"fallback\"" }];
      d.status.data_stages = stages; d.status.data_mode = stages.join("+");
      return [200, { data_mode: d.status.data_mode, data_stages: stages }];
    }
    if (path === "/api/server") return [400, { error: "The demo has no server to change." }];
    if (path === "/api/car-info") {
      const infos = d.info[body.car]; if (!infos) return [400, { error: "Not in the demo: " + body.car }];
      const levels = Object.keys(infos).map(Number).sort((a, b) => a - b), want = +body.ec_level || 0;
      const at = levels.filter(l => l <= want).pop() ?? 0, info = structuredClone(infos[at]);
      return [200, Object.assign(info, { ec_level: want, acquisition: body.acquisition || info.acquisition, restoration: body.restoration || info.restoration })];
    }
    if (path === "/api/simulate") {
      if (!d.runs[body.car]) return [400, { error: "Not in the demo: " + body.car }];
      const r = structuredClone(await sim(body.car)), k = 1 + (Math.random() - 0.5) * 0.02;
      const setup = { ...body }; delete setup.clamp_gear_frames; r.setup = Object.assign(r.setup || {}, setup);
      if (r.report && r.report.race) scaleRace(r.report.race, k);
      if (typeof r.display === "number") { const mph = r.unit === "mph"; r.display = r3(mph ? r.display / k : r.display * k); r.value = mph ? -r.display : r.display; }
      return [200, r];
    }
    if (path === "/api/jobs" && method === "POST") {
      const req = body.request || {}; if (!d.runs[req.car]) return [400, { error: "Not in the demo: " + req.car }];
      const job = newJob(d, req); return [200, { id: job.id, state: state(job) }];
    }
    if (path === "/api/jobs") {
      const list = jobs.map(j => summary(d, j));
      return [200, { jobs: list, running: list.filter(j => j.state === "running").length }];
    }
    if (path === "/api/jobs/clear") { jobs = jobs.filter(j => ["running", "queued"].includes(state(j))); save(); return [200, { ok: true }]; }
    if ((mm = path.match(/^\/api\/jobs\/(\d+)(?:\/(cancel|finish|delete))?$/))) {
      const job = jobs.find(j => j.id === +mm[1]); if (!job) return [404, { error: "no such job" }];
      if (mm[2] === "cancel") { if (["running", "queued"].includes(state(job))) { job.state = "cancelled"; job.dur = Math.max(0, now() - job.start); save(); } return [200, { ok: true }]; }
      if (mm[2] === "finish") { if (state(job) === "running") { job.dur = Math.max(0.5, now() - job.start); job.state = "done"; save(); } return [200, { ok: true }]; }
      if (mm[2] === "delete") { jobs = jobs.filter(j => j !== job); save(); return [200, { ok: true }]; }
      const s = state(job), since = +q.get("since") || 0;
      const t = s === "done" ? job.dur : s === "running" ? now() - job.start : 0;
      const p = s === "queued" ? { events: [], best: null } : progress(d, job, t);
      const out = { id: job.id, state: s, elapsed: t, error: null, request: job.request, best: p.best,
        events: p.events.slice(since), next: p.events.length, queue_position: summary(d, job).queue_position };
      if (s === "done") { out.result = makeResult(d, job); out.best = null; }
      if (s === "cancelled") out.error = "cancelled";
      return [200, out];
    }
    return [404, { error: "Not available in the demo" }];
  }

  window.fetch = async (input, init = {}) => {
    const u = new URL(typeof input === "string" ? input : input.url, location.href);
    if (!u.pathname.startsWith("/api/")) return realFetch(input, init);
    let body; try { body = init.body ? JSON.parse(init.body) : undefined; } catch (e) {}
    await sleep(30 + Math.random() * 60);
    const [status, obj] = await route((init.method || "GET").toUpperCase(), u.pathname, u.searchParams, body);
    return new Response(JSON.stringify(obj), { status, headers: { "Content-Type": "application/json" } });
  };
  /* the UI reads the server's saved settings with one synchronous request; the demo has none,
     so its settings stay in this browser */
  const open = XMLHttpRequest.prototype.open;
  XMLHttpRequest.prototype.open = function (method, url, ...rest) {
    if (String(url).startsWith("/api/")) url = "data:application/json,%7B%7D";
    return open.call(this, method, url, ...rest);
  };
})();

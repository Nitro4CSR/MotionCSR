// Motion CSR online result cache relay (Cloudflare Workers + D1).
//
// The relay stores results; it never runs the optimizer.  Everyone may submit and everyone may look
// up.  Every check runs automatically:
//
// * Validity: every client replays every result it gets exactly before it uses it, and a result
//   that does not reproduce is never used.  The client then reports it (`/v1/reports`); a result
//   reported by as many senders as computed it is no longer served.
// * Availability: a result is served once MIN_CONFIRMATIONS different senders submitted exactly it
//   (the engine is deterministic: honest computers give byte-identical results, whatever their
//   thread count).  1 (2026-12-21): at once, from the first sender; a result that does not
//   reproduce is caught by the replay above.  With several results for one search, the best
//   (lowest `value`) is served.
// * Age: a daily job deletes what nobody used for UNUSED_DAYS days (results of an old simulation
//   version or of car data a game update changed are no longer asked for), unconfirmed results
//   after PENDING_DAYS days, and the bookkeeping of both.
//
// The administrator token (the developer's computer) makes a result trusted: served at once, not
// affected by reports.  Senders are told apart by a salted daily hash of their address; no address
// is stored.
//
//   GET  /v1/health                         {ok, protocol}
//   GET  /v1/results/:engine/:key           200 {value, id} | 404
//   POST /v1/results                        {engine, key, kind, payload, value}: a result computed by
//                                           the sender (202 counted, 200 already counted, 429 quota)
//   POST /v1/reports                        {engine, key, id}: the sender's exact replay of a served
//                                           result failed
//   GET  /v1/stats                          {searches, engines}: how many searches are served, of how
//                                           many engine versions (public, counts only; 10 min edge cache)
//   GET  /v1/admin/stats                    counts (token)
//   GET  /v1/admin/candidates?engine=E&after=K&limit=N   results with their payloads (token)
//   POST /v1/admin/revoke {engine, key, id?} withdraw results (token)
//   POST /v1/admin/purge {keep: [engine]}   drop every result of the other engines (token)
//
// Secrets: ADMIN_TOKEN, CLIENT_SALT.  Variables: see wrangler.toml.

const PROTOCOL = 2;
const HEX64 = /^[0-9a-f]{64}$/;
const KINDS = new Set(["search"]);
const MAX_BODY = 160 * 1024;
const MAX_PART = 64 * 1024;
const DAY = 86400;

const json = (status, body) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" },
  });
const now = () => Math.floor(Date.now() / 1000);
const num = (v, d) => (Number.isFinite(Number(v)) && Number(v) > 0 ? Number(v) : d);
const settings = (env) => ({
  confirmations: num(env.MIN_CONFIRMATIONS, 1),
  perDay: num(env.SUBMISSIONS_PER_DAY, 200),
  unusedDays: num(env.UNUSED_DAYS, 60),
  pendingDays: num(env.PENDING_DAYS, 14),
});

async function sha256hex(text) {
  const d = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(d)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Whether the request carries the administrator token (compared as hashes, in constant time). */
async function isAdmin(request, env) {
  const auth = request.headers.get("authorization") || "";
  if (!env.ADMIN_TOKEN || !auth.startsWith("Bearer ")) return false;
  const [a, b] = await Promise.all([sha256hex(auth.slice(7)), sha256hex(env.ADMIN_TOKEN)]);
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

const today = () => new Date().toISOString().slice(0, 10);

/** The sender as a salted hash of its address (stable, so one sender counts once per result). */
async function clientId(request, env) {
  const ip = request.headers.get("cf-connecting-ip") || "local";
  return (await sha256hex(`${env.CLIENT_SALT || "motion-csr"}|${ip}`)).slice(0, 32);
}

/** Counts one submission or report of this sender today; false over the daily quota. */
async function withinQuota(env, client) {
  const q = await env.DB.prepare(
    "INSERT INTO quota (day, client, count) VALUES (?1, ?2, 1) ON CONFLICT (day, client) DO UPDATE SET count = count + 1 RETURNING count"
  ).bind(today(), client).first();
  return q.count <= settings(env).perDay;
}

async function readBody(request) {
  const len = Number(request.headers.get("content-length") || 0);
  if (len > MAX_BODY) return { error: "body too large" };
  const text = await request.text();
  if (text.length > MAX_BODY) return { error: "body too large" };
  try {
    const body = JSON.parse(text);
    return body && typeof body === "object" && !Array.isArray(body) ? { body } : { error: "not an object" };
  } catch {
    return { error: "invalid JSON" };
  }
}

/** A submitted result checked for shape and size. */
function checkEntry(b) {
  const { engine, key, kind, payload, value } = b;
  if (!HEX64.test(engine || "") || !HEX64.test(key || "")) return { error: "engine and key must be 64 hex digits" };
  if (!KINDS.has(kind)) return { error: "unsupported kind" };
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) return { error: "payload must be an object" };
  if (payload.engine !== engine || payload.kind !== kind) return { error: "payload does not match engine and kind" };
  if (!value || typeof value !== "object" || Array.isArray(value)) return { error: "value must be an object" };
  if (typeof value.value !== "number" || !Number.isFinite(value.value)) return { error: "value.value must be a number" };
  const p = JSON.stringify(payload), v = JSON.stringify(value);
  if (p.length > MAX_PART || v.length > MAX_PART) return { error: "entry too large" };
  return { entry: { engine, key, kind, payload: p, value: v, objective: value.value } };
}

/** The served result of a key: trusted, or confirmed and not disproved; the best first. */
const SERVED = `SELECT vhash, value, last_used FROM candidates
  WHERE engine = ?1 AND key = ?2 AND (trusted = 1 OR (votes >= ?3 AND rejections < votes))
  ORDER BY objective ASC, trusted DESC, votes DESC, created ASC LIMIT 1`;

async function getResult(env, engine, key) {
  if (!HEX64.test(engine) || !HEX64.test(key)) return json(400, { error: "engine and key must be 64 hex digits" });
  const row = await env.DB.prepare(SERVED).bind(engine, key, settings(env).confirmations).first();
  if (!row) return json(404, { error: "not found" });
  const t = now();
  // in use: kept another UNUSED_DAYS days (written at most once a day)
  if (row.last_used < t - DAY) {
    await env.DB.prepare("UPDATE candidates SET last_used = ?4 WHERE engine = ?1 AND key = ?2 AND vhash = ?3")
      .bind(engine, key, row.vhash, t).run();
  }
  return new Response(`{"value":${row.value},"id":"${row.vhash}"}`, {
    headers: { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" },
  });
}

async function postResult(request, env) {
  const { body, error } = await readBody(request);
  if (error) return json(400, { error });
  const { entry, error: bad } = checkEntry(body);
  if (bad) return json(400, { error: bad });
  const t = now();
  const vhash = await sha256hex(entry.value);
  const admin = await isAdmin(request, env);
  const client = admin ? "admin" : await clientId(request, env);
  if (!admin && !(await withinQuota(env, client))) return json(429, { error: "daily limit reached" });
  const res = await env.DB.batch([
    env.DB.prepare(
      `INSERT INTO candidates (engine, key, vhash, kind, payload, value, objective, votes, rejections, trusted, created, last_used)
       VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 0, ?8, ?8) ON CONFLICT DO NOTHING`
    ).bind(entry.engine, entry.key, vhash, entry.kind, entry.payload, entry.value, entry.objective, t),
    env.DB.prepare("INSERT INTO marks (engine, key, vhash, client, mark) VALUES (?1, ?2, ?3, ?4, 'vote') ON CONFLICT DO NOTHING")
      .bind(entry.engine, entry.key, vhash, client),
  ]);
  if (!res[1].meta.changes) return json(200, { status: "already counted" });
  await env.DB.prepare(
    `UPDATE candidates SET votes = votes + 1, last_used = MAX(last_used, ?4), trusted = MAX(trusted, ?5)
     WHERE engine = ?1 AND key = ?2 AND vhash = ?3`
  ).bind(entry.engine, entry.key, vhash, t, admin ? 1 : 0).run();
  return json(admin ? 201 : 202, { status: admin ? "trusted" : "counted" });
}

async function postReport(request, env) {
  const { body, error } = await readBody(request);
  if (error) return json(400, { error });
  const { engine, key, id } = body;
  if (!HEX64.test(engine || "") || !HEX64.test(key || "") || !HEX64.test(id || "")) {
    return json(400, { error: "engine, key and id must be 64 hex digits" });
  }
  const client = await clientId(request, env);
  if (!(await withinQuota(env, client))) return json(429, { error: "daily limit reached" });
  const known = await env.DB.prepare("SELECT 1 FROM candidates WHERE engine = ?1 AND key = ?2 AND vhash = ?3")
    .bind(engine, key, id).first();
  if (!known) return json(404, { error: "no such result" });
  const r = await env.DB.prepare("INSERT INTO marks (engine, key, vhash, client, mark) VALUES (?1, ?2, ?3, ?4, 'reject') ON CONFLICT DO NOTHING")
    .bind(engine, key, id, client).run();
  if (!r.meta.changes) return json(200, { status: "already counted" });
  await env.DB.prepare("UPDATE candidates SET rejections = rejections + 1 WHERE engine = ?1 AND key = ?2 AND vhash = ?3")
    .bind(engine, key, id).run();
  return json(202, { status: "counted" });
}

// The public count (2026-12-22, the README's "online cache" badge): searches with a result that is
// served, over all engine versions.  Counts only, no keys, payloads or senders.  Answered from the
// edge cache for 10 minutes, so a badge never adds database load.
async function publicStats(request, env, ctx) {
  const cache = typeof caches !== "undefined" ? caches.default : null;
  const cacheKey = new Request(new URL("/v1/stats", request.url).toString());
  if (cache) {
    const hit = await cache.match(cacheKey);
    if (hit) return hit;
  }
  const c = settings(env).confirmations;
  const row = await env.DB.prepare(
    `SELECT COUNT(*) AS searches, COUNT(DISTINCT engine) AS engines FROM
       (SELECT engine, key FROM candidates WHERE trusted = 1 OR (votes >= ?1 AND rejections < votes)
        GROUP BY engine, key)`
  ).bind(c).first();
  const res = new Response(JSON.stringify({ searches: row.searches, engines: row.engines }), {
    status: 200,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "cache-control": "public, max-age=600",
      "access-control-allow-origin": "*",
    },
  });
  if (cache) ctx.waitUntil(cache.put(cacheKey, res.clone()));
  return res;
}

async function admin(request, env, path, url) {
  if (!(await isAdmin(request, env))) return json(401, { error: "administrator token required" });
  if (request.method === "GET" && path === "/v1/admin/stats") {
    const c = settings(env).confirmations;
    const { results } = await env.DB.prepare(
      `SELECT engine, COUNT(*) AS results,
              SUM(trusted = 1 OR (votes >= ?1 AND rejections < votes)) AS servable,
              SUM(trusted) AS trusted, SUM(rejections > 0) AS reported
       FROM candidates GROUP BY engine`
    ).bind(c).all();
    return json(200, { min_confirmations: c, engines: results });
  }
  if (request.method === "GET" && path === "/v1/admin/candidates") {
    const engine = url.searchParams.get("engine") || "";
    const after = url.searchParams.get("after") || "";
    const limit = Math.min(100, Math.max(1, Number(url.searchParams.get("limit") || 50)));
    if (!HEX64.test(engine)) return json(400, { error: "engine must be 64 hex digits" });
    const { results } = await env.DB.prepare(
      `SELECT key, vhash AS id, payload, value, votes, rejections, trusted FROM candidates
       WHERE engine = ?1 AND key || vhash > ?2 ORDER BY key, vhash LIMIT ?3`
    ).bind(engine, after, limit).all();
    return json(200, {
      candidates: results.map((r) => ({ ...r, payload: JSON.parse(r.payload), value: JSON.parse(r.value) })),
    });
  }
  if (request.method !== "POST") return json(405, { error: "method not allowed" });
  const { body, error } = await readBody(request);
  if (error) return json(400, { error });
  if (path === "/v1/admin/revoke") {
    if (!HEX64.test(body.engine || "") || !HEX64.test(body.key || "") || (body.id && !HEX64.test(body.id))) {
      return json(400, { error: "engine, key (and id) must be 64 hex digits" });
    }
    const where = body.id ? "engine = ?1 AND key = ?2 AND vhash = ?3" : "engine = ?1 AND key = ?2";
    const args = body.id ? [body.engine, body.key, body.id] : [body.engine, body.key];
    const res = await env.DB.batch([
      env.DB.prepare(`DELETE FROM candidates WHERE ${where}`).bind(...args),
      env.DB.prepare(`DELETE FROM marks WHERE ${where}`).bind(...args),
    ]);
    return json(res[0].meta.changes ? 200 : 404, { removed: res[0].meta.changes });
  }
  if (path === "/v1/admin/purge") {
    const keep = Array.isArray(body.keep) ? body.keep.filter((e) => HEX64.test(e)) : [];
    if (!keep.length) return json(400, { error: "keep must list at least one engine" });
    const marks = keep.map((_, i) => `?${i + 1}`).join(", ");
    const res = await env.DB.batch([
      env.DB.prepare(`DELETE FROM candidates WHERE engine NOT IN (${marks})`).bind(...keep),
      env.DB.prepare(`DELETE FROM marks WHERE engine NOT IN (${marks})`).bind(...keep),
    ]);
    return json(200, { removed: res[0].meta.changes });
  }
  return json(404, { error: "not found" });
}

/** The daily clean-up (Cron Trigger): unused results, unconfirmed results, their bookkeeping. */
async function cleanUp(env) {
  const s = settings(env);
  const t = now();
  const res = await env.DB.batch([
    env.DB.prepare("DELETE FROM candidates WHERE last_used < ?1").bind(t - s.unusedDays * DAY),
    env.DB.prepare("DELETE FROM candidates WHERE trusted = 0 AND votes < ?1 AND created < ?2")
      .bind(s.confirmations, t - s.pendingDays * DAY),
    env.DB.prepare(
      `DELETE FROM marks WHERE NOT EXISTS (SELECT 1 FROM candidates c
         WHERE c.engine = marks.engine AND c.key = marks.key AND c.vhash = marks.vhash)`
    ),
    env.DB.prepare("DELETE FROM quota WHERE day < ?1").bind(new Date((t - 2 * DAY) * 1000).toISOString().slice(0, 10)),
  ]);
  return { unused: res[0].meta.changes, unconfirmed: res[1].meta.changes, marks: res[2].meta.changes };
}

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "");
    try {
      if (path === "/v1/health" && request.method === "GET") return json(200, { ok: true, protocol: PROTOCOL });
      if (path === "/v1/stats" && request.method === "GET") return await publicStats(request, env, ctx);
      const m = path.match(/^\/v1\/results\/([^/]+)\/([^/]+)$/);
      if (m && request.method === "GET") return await getResult(env, m[1], m[2]);
      if (path === "/v1/results" && request.method === "POST") return await postResult(request, env);
      if (path === "/v1/reports" && request.method === "POST") return await postReport(request, env);
      if (path === "/v1/admin/cleanup" && request.method === "POST") {
        if (!(await isAdmin(request, env))) return json(401, { error: "administrator token required" });
        return json(200, await cleanUp(env));
      }
      if (path.startsWith("/v1/admin/")) return await admin(request, env, path, url);
      return json(404, { error: "not found" });
    } catch (e) {
      // no details: errors may mention the database
      console.error(e);
      return json(500, { error: "relay error" });
    }
  },
  async scheduled(controller, env, ctx) {
    ctx.waitUntil(cleanUp(env).then((r) => console.log("clean-up", JSON.stringify(r))));
  },
};

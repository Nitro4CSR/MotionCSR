// Protocol test of the relay: node test/relay.test.mjs [BASE_URL] (default http://localhost:8787).
// For `wrangler dev --local` on a fresh local database (it fills quotas): set ADMIN_TOKEN to the one
// in .dev.vars.  Senders are simulated with the CF-Connecting-IP header, which only the local
// relay takes from the request (Cloudflare sets it itself).
import assert from "node:assert/strict";

const BASE = process.argv[2] || "http://localhost:8787";
const TOKEN = process.env.ADMIN_TOKEN;
assert.ok(TOKEN, "set ADMIN_TOKEN");
const hex = (n) => n.toString(16).padStart(64, "0");
const E = hex(0xe1), E2 = hex(0xe2);
const result = (value, extra = {}) => ({ car: "X_2020", value, tune: [2.950000047683716, 0.97, 0.6], ...extra });
const entry = (key, value = result(7.115759372711182), engine = E) => ({
  engine, key, kind: "search",
  payload: { schema: 2, kind: "search", engine, data: hex(1), car: "performance-v1", request: { goal: "half_mile" } },
  value,
});
async function call(method, path, body, { ip = "10.0.0.1", admin = false } = {}) {
  const headers = { "content-type": "application/json", "cf-connecting-ip": ip };
  if (admin) headers.authorization = `Bearer ${TOKEN}`;
  const r = await fetch(BASE + path, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  return { status: r.status, body: await r.json() };
}
const get = (key, engine = E) => call("GET", `/v1/results/${engine}/${key}`);
const submit = (e, ip, admin = false) => call("POST", "/v1/results", e, { ip, admin });
let n = 0;
const check = async (name, f) => { await f(); n++; console.log("ok", name); };

await check("health", async () => assert.deepEqual((await call("GET", "/v1/health")).body, { ok: true, protocol: 2 }));
await check("unknown key: 404", async () => assert.equal((await get(hex(10))).status, 404));
await check("served at once from the first sender, exactly; the same sender twice counts once", async () => {
  assert.equal((await submit(entry(hex(10)), "10.0.0.1")).status, 202);
  const got = await get(hex(10));
  assert.equal(got.status, 200);
  assert.deepEqual(got.body.value, entry(hex(10)).value);
  assert.match(got.body.id, /^[0-9a-f]{64}$/);
  assert.equal((await submit(entry(hex(10)), "10.0.0.1")).status, 200);
});
await check("a second sender with exactly the same result adds a vote", async () => {
  assert.equal((await submit(entry(hex(10)), "10.0.0.2")).status, 202);
  assert.equal((await get(hex(10))).body.id, (await get(hex(10))).body.id);
});
await check("of several results for one search the best is served", async () => {
  assert.equal((await submit(entry(hex(11), result(7.1)), "10.0.0.1")).status, 202);
  assert.equal((await get(hex(11))).body.value.value, 7.1);
  assert.equal((await submit(entry(hex(11), result(7.0)), "10.0.0.2")).status, 202);
  assert.equal((await get(hex(11))).body.value.value, 7.0);
});
await check("one report withdraws a result one sender submitted", async () => {
  await submit(entry(hex(14)), "10.0.0.1");
  const id = (await get(hex(14))).body.id;
  assert.equal((await call("POST", "/v1/reports", { engine: E, key: hex(14), id }, { ip: "10.0.1.9" })).status, 202);
  assert.equal((await get(hex(14))).status, 404);
});
await check("reports: a result rejected by as many senders as computed it is withdrawn", async () => {
  const id = (await get(hex(10))).body.id;
  assert.equal((await call("POST", "/v1/reports", { engine: E, key: hex(10), id }, { ip: "10.0.1.1" })).status, 202);
  assert.equal((await call("POST", "/v1/reports", { engine: E, key: hex(10), id }, { ip: "10.0.1.1" })).status, 200);
  assert.equal((await get(hex(10))).status, 200); // 2 votes, 1 rejection
  await call("POST", "/v1/reports", { engine: E, key: hex(10), id }, { ip: "10.0.1.2" });
  assert.equal((await get(hex(10))).status, 404); // 2 votes, 2 rejections
  await submit(entry(hex(10)), "10.0.0.9"); // another sender computes it again: 3 votes
  assert.equal((await get(hex(10))).status, 200);
  assert.equal((await call("POST", "/v1/reports", { engine: E, key: hex(10), id: hex(99) }, { ip: "10.0.1.3" })).status, 404);
});
await check("the administrator's result is served at once and survives reports", async () => {
  assert.equal((await submit(entry(hex(12)), "10.0.0.1", true)).status, 201);
  const got = await get(hex(12));
  assert.equal(got.status, 200);
  for (const ip of ["10.0.2.1", "10.0.2.2", "10.0.2.3"]) await call("POST", "/v1/reports", { engine: E, key: hex(12), id: got.body.id }, { ip });
  assert.equal((await get(hex(12))).status, 200);
});
await check("admin endpoints need the token", async () => {
  assert.equal((await call("GET", "/v1/admin/stats")).status, 401);
  assert.equal((await call("POST", "/v1/admin/cleanup", {})).status, 401);
  assert.equal((await call("POST", "/v1/admin/revoke", { engine: E, key: hex(12) })).status, 401);
  const wrong = await fetch(`${BASE}/v1/admin/stats`, { headers: { authorization: "Bearer wrong" } });
  assert.equal(wrong.status, 401);
});
await check("stats and candidates", async () => {
  const s = (await call("GET", "/v1/admin/stats", undefined, { admin: true })).body;
  assert.equal(s.min_confirmations, 1);
  const e = s.engines.find((x) => x.engine === E);
  assert.equal(e.results, 5); // keys 10, 11 (two results), 12, 14 (withdrawn)
  assert.equal(e.servable, 4);
  const c = (await call("GET", `/v1/admin/candidates?engine=${E}`, undefined, { admin: true })).body.candidates;
  assert.equal(c.length, 5);
  assert.deepEqual(c[0].payload, entry(hex(10)).payload);
});
await check("public stats: counts only, no token needed, cacheable", async () => {
  const r = await fetch(`${BASE}/v1/stats`);
  assert.equal(r.status, 200);
  assert.match(r.headers.get("cache-control"), /public, max-age=600/);
  const s = await r.json();
  assert.deepEqual(Object.keys(s).sort(), ["engines", "searches"]);
  assert.equal(s.searches, 3); // keys 10, 11, 12 (14 withdrawn)
  assert.equal(s.engines, 1);
});
await check("malformed entries are refused", async () => {
  const bad = [entry("xyz"), { ...entry(hex(13)), kind: "cold" }, { ...entry(hex(13)), engine: E2 },
               entry(hex(13), [1]), entry(hex(13), { car: "X" }), entry(hex(13), result(7, { big: "x".repeat(70000) }))];
  for (const b of bad) assert.equal((await submit(b, "10.0.3.1")).status, 400, JSON.stringify(b).slice(0, 60));
  const r = await fetch(`${BASE}/v1/results`, { method: "POST", body: "{not json" });
  assert.equal(r.status, 400);
  assert.equal((await call("GET", `/v1/results/${E}/..%2F..`)).status, 400);
});
await check("daily quota per sender", async () => {
  let last;
  for (let i = 0; i < 210 && (!last || last.status !== 429); i++) last = await submit(entry(hex(1000 + i)), "10.0.9.9");
  assert.equal(last.status, 429);
  assert.equal((await submit(entry(hex(2000)), "10.0.9.8")).status, 202); // others are not affected
});
await check("revoke and purge (administrator)", async () => {
  assert.equal((await call("POST", "/v1/admin/revoke", { engine: E, key: hex(12) }, { admin: true })).status, 200);
  assert.equal((await get(hex(12))).status, 404);
  await submit(entry(hex(20), result(5), E2), "10.0.0.1", true);
  assert.equal((await get(hex(20), E2)).status, 200);
  const p = await call("POST", "/v1/admin/purge", { keep: [E] }, { admin: true });
  assert.equal(p.body.removed, 1);
  assert.equal((await get(hex(20), E2)).status, 404);
  assert.equal((await get(hex(10))).status, 200);
});
await check("clean-up keeps what is used and fresh", async () => {
  const r = (await call("POST", "/v1/admin/cleanup", {}, { admin: true })).body;
  assert.deepEqual(r, { unused: 0, unconfirmed: 0, marks: 0 });
  assert.equal((await get(hex(10))).status, 200);
});
console.log(`${n} checks passed`);

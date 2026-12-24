//! Persistent result cache.
//!
//! * key = SHA-256 of the canonical JSON (sorted keys, compact) of
//!   `{schema, kind, engine, data, car, request}` (plus the shift margin, a manual launch, the
//!   30 FPS input phase and the track condition where they are not at their defaults), where
//!   - `engine` = compile-time fingerprint of the simulation code (`engine_scope.rs`, `build.rs`):
//!     identical for identical simulation sources on every machine and compiler, so precomputed
//!     caches can be shipped; a change to the simulation invalidates every entry, a change to the
//!     launcher, the web UI or the downloader none;
//!   - `data` = the car's performance fingerprint (`CarDataRepository::performance_fingerprint`):
//!     every input the engine takes for the car (its JSON, curves, fusion, tuning, progression, PP
//!     tables) without the car's own name, so an update keeps the entries of the cars it does not
//!     touch and cars with identical performance share every entry; `car` = [`SHARED_CAR`];
//!   - `request` = the canonical request (defaults filled, empty limits dropped) with its car name
//!     replaced by [`SHARED_CAR`]: the car is identified by `data` alone;
//! * the entries of one engine live in one append-only file, `<dir>/results-v2-<engine>.pack` (the
//!   first 16 hex digits of the engine fingerprint).  Files of other engines can never hit; the
//!   first write deletes them.  A record is
//!   `C5 2A | length (LEB128) | SHA-256 of the key (32 bytes) | CRC-32 | value`: the value is its
//!   compact JSON, compressed with raw deflate and the preset dictionary
//!   `result_cache_dictionary.txt` (part of the format: another dictionary needs another file
//!   name).  An empty value marks a removed entry; the last record of a key counts.  The key is
//!   identified by its 256-bit hash; the CRC rejects a damaged record and the reader resumes at
//!   the next record that checks out, so a write cut off by a crash loses only that record;
//! * every record is written with one append, so concurrent writers do not mix records;
//! * the cache only stores and returns data: callers re-replay every hit exactly before returning it
//!   (`optimizer_request`), so a stale or tampered entry degrades to a miss, never to a wrong result;
//! * predecessors (2026-12-21): a change to a fingerprinted file that leaves the simulation as it
//!   is (shown by an A/B run of the benchmark builds, bit for bit) still gives a new engine.  Such
//!   an earlier engine is listed in [`SAME_SIMULATION`]; a miss is then looked up under its
//!   fingerprint too (its pack file, kept, and the relay), and a hit is stored under the new key.
//!   Hits are replayed exactly like any other.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::sha256::{Sha256, sha256_hex};

pub const CACHE_SCHEMA: u64 = 2;

/// Engines with the same simulation as an earlier one: (engine, its predecessors), each pair
/// checked by an A/B run of the benchmark builds (`android/bench_requests.jsonl`, no cache, every
/// result identical apart from its timing) before it is listed here.  This file is outside the
/// engine fingerprint, so listing a pair does not change either engine.
pub const SAME_SIMULATION: &[(&str, &[&str])] = &[
    // 2026-12-21, three-stage game data (metadata.rs, car_fallback.rs, car_repository.rs): 19 of
    // 19 benchmark builds identical
    (
        "f0528a09f915ddb03ba8679c6451e7d861a650a9912233aef4ba7d5e882529d1",
        &["a0740c1227aaa15322ccef805dfe26843c9a7072098e8e9ca2b57cf8f538cf47"],
    ),
];

/// The predecessors of this engine (see [`SAME_SIMULATION`]).
fn predecessors() -> &'static [&'static str] {
    SAME_SIMULATION
        .iter()
        .find(|(e, _)| *e == engine_fingerprint())
        .map_or(&[], |(_, p)| *p)
}

/// The `car` component of every key, and the car name in its `request`: entries are shared by all
/// cars with the same performance fingerprint (`data`).  A hit is returned for the requesting car
/// by [`for_car`] after the usual exact replay on that car.
pub const SHARED_CAR: &str = "performance-v1";

/// Compile-time engine fingerprint (see `build.rs`).
pub fn engine_fingerprint() -> &'static str {
    env!("CSR2_ENGINE_FINGERPRINT")
}

/// Canonical compact JSON with object keys sorted at every level (independent of serde_json's
/// map ordering features). Floats use serde_json's shortest round-trip representation.
pub fn canonical_json(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap());
                out.push(':');
                write_canonical(&m[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap()),
    }
}

/// Full key payload of one cache entry.
/// `input_grid`: the 30 FPS input phase of the search (`kernel::car_grid`), None at 60 FPS.
pub fn key_payload(
    kind: &str,
    data: &str,
    car: &str,
    request: &Value,
    input_grid: Option<i32>,
) -> Value {
    // the car is identified by `data`; its name would keep cars of one performance apart
    let mut request = request.clone();
    if let Some(o) = request.as_object_mut() {
        for k in ["car", "crdb"] {
            if o.get(k).is_some_and(Value::is_string) {
                o.insert(k.into(), json!(SHARED_CAR));
            }
        }
    }
    let mut v = json!({
        "schema": CACHE_SCHEMA,
        "kind": kind,
        "engine": engine_fingerprint(),
        "data": data,
        "car": car,
        "request": request,
    });
    // optional parts, absent at their defaults: shift margin 0, automatic launch, 60 FPS, dry
    let guard = crate::kernel::shift_guard();
    if guard > 0 {
        v["shift_margin"] = json!(guard);
    }
    if crate::kernel::manual_launch() {
        v["launch_mode"] = json!("manual");
    }
    if let Some(phase) = input_grid {
        v["input_grid"] = json!({"fps": 30, "phase": phase});
    }
    if let Some(w) = crate::kernel::weather() {
        v["track_condition"] = crate::track_conditions::cache_key(&w);
    }
    v
}

/// A stored result as the result of `crdb`: every string naming the car that computed it (the
/// result's `car`) names `crdb` instead.  Identity for a result of `crdb` itself.
pub fn for_car(mut hit: Value, crdb: &str) -> Value {
    let Some(from) = hit.get("car").and_then(Value::as_str).map(str::to_string) else {
        return hit;
    };
    if from != crdb {
        rename(&mut hit, &from, crdb);
    }
    hit
}

fn rename(v: &mut Value, from: &str, to: &str) {
    match v {
        Value::String(s) if s == from => *s = to.to_string(),
        Value::Array(a) => a.iter_mut().for_each(|x| rename(x, from, to)),
        Value::Object(o) => o.values_mut().for_each(|x| rename(x, from, to)),
        _ => {}
    }
}

pub fn key_of(payload: &Value) -> String {
    sha256_hex(canonical_json(payload).as_bytes())
}

/// File name prefix of a pack file (format version 2).
const PACK_PREFIX: &str = "results-v2-";
/// First two bytes of every record.
const MAGIC: [u8; 2] = [0xC5, 0x2A];
/// Preset deflate dictionary of the stored values (sample values of the first caches).
const DICTIONARY: &[u8] = include_bytes!("result_cache_dictionary.txt");

type Key = [u8; 32];
/// What the relay answered for a key: (engine, key, the relay's id of the answer).
type Fetched = (String, String, String);
/// Records of pack files: key -> compressed value.
type Records = HashMap<Key, Vec<u8>>;

/// The records of the pack file as this process read them, plus its own writes.
#[derive(Debug, Default)]
struct Store {
    /// key -> compressed value (empty: removed)
    entries: HashMap<Key, Vec<u8>>,
    /// the first write deletes the files of other engines
    cleaned: bool,
}

#[derive(Clone, Debug)]
pub struct ResultCache {
    dir: Option<PathBuf>,
    store: Arc<Mutex<Option<Store>>>,
    /// The shared relay behind this cache (`online_cache`), if any.
    online: Option<Arc<crate::online_cache::Online>>,
    /// Keys answered by the relay in this run, with the engine and key the relay answered for and
    /// its id of the answer (a failed replay is reported with them).
    fetched: Arc<Mutex<HashMap<Key, Fetched>>>,
    /// The pack files of the predecessors (read on first use): key -> compressed value.
    previous: Arc<Mutex<Option<Records>>>,
    /// The predecessors (tests set their own).
    preds: &'static [&'static str],
}

impl ResultCache {
    /// Cache rooted at `dir` (created on first write).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: Some(dir.into()),
            store: Arc::default(),
            online: None,
            fetched: Arc::default(),
            previous: Arc::default(),
            preds: predecessors(),
        }
    }

    /// The same cache with the shared relay behind it (full build searches only).
    pub fn with_online(mut self, online: Option<crate::online_cache::Online>) -> Self {
        self.online = online.map(Arc::new);
        self
    }

    pub fn online(&self) -> Option<&crate::online_cache::Online> {
        self.online.as_deref()
    }

    /// A cache that never hits and never writes.
    pub fn disabled() -> Self {
        Self {
            dir: None,
            store: Arc::default(),
            online: None,
            fetched: Arc::default(),
            previous: Arc::default(),
            preds: predecessors(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.dir.is_some()
    }

    pub fn root(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The pack file of this engine.
    pub fn pack_path(&self) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        Some(dir.join(format!("{PACK_PREFIX}{}.pack", &engine_fingerprint()[..16])))
    }

    /// Runs `f` on the store; the pack file is read on first use.
    fn with_store<T>(&self, f: impl FnOnce(&mut Store) -> T) -> Option<T> {
        let path = self.pack_path()?;
        let mut guard = self.store.lock().unwrap_or_else(|e| e.into_inner());
        let store = guard.get_or_insert_with(|| Store {
            entries: read_pack(&std::fs::read(&path).unwrap_or_default()),
            cleaned: false,
        });
        Some(f(store))
    }

    /// The pack file of an engine in this cache's folder.
    fn pack_of(&self, engine: &str) -> Option<PathBuf> {
        let dir = self.dir.as_ref()?;
        Some(dir.join(format!(
            "{PACK_PREFIX}{}.pack",
            &engine[..engine.len().min(16)]
        )))
    }

    /// The key of `payload` under an earlier engine.
    fn key_under(payload: &Value, engine: &str) -> Key {
        let mut p = payload.clone();
        p["engine"] = json!(engine);
        key_bytes(&p)
    }

    /// Stored value for this exact key payload, if present and intact; on a miss, the value stored
    /// for it under a predecessor engine, else the relay's for this engine or a predecessor (kept
    /// here, under this engine's key, once found).
    pub fn get(&self, payload: &Value) -> Option<Value> {
        let key = key_bytes(payload);
        let packed = self.with_store(|s| s.entries.get(&key).cloned())?;
        // an entry removed here (its replay failed) is not taken from a predecessor again
        let removed = packed.as_ref().is_some_and(|p| p.is_empty());
        if let Some(packed) = packed.filter(|p| !p.is_empty()) {
            return serde_json::from_slice(&inflate(&packed)?).ok();
        }
        if !removed && !self.preds.is_empty() {
            let mut guard = self.previous.lock().unwrap_or_else(|e| e.into_inner());
            let prev = guard.get_or_insert_with(|| {
                let mut all = HashMap::new();
                for e in self.preds {
                    if let Some(path) = self.pack_of(e) {
                        all.extend(read_pack(&std::fs::read(path).unwrap_or_default()));
                    }
                }
                all
            });
            let found = self.preds.iter().find_map(|e| {
                prev.get(&Self::key_under(payload, e))
                    .filter(|p| !p.is_empty())
                    .cloned()
            });
            drop(guard);
            if let Some(packed) = found
                && let Some(value) = inflate(&packed).and_then(|j| serde_json::from_slice(&j).ok())
            {
                self.write(key, packed);
                return Some(value);
            }
        }
        let online = self
            .online
            .as_ref()
            .filter(|_| crate::online_cache::Online::shares(payload))?;
        let (engine, k, (value, id)) = std::iter::once(engine_fingerprint())
            .chain(self.preds.iter().copied())
            .find_map(|e| {
                let k = if e == engine_fingerprint() {
                    hex(&key)
                } else {
                    hex(&Self::key_under(payload, e))
                };
                online.fetch(e, &k).map(|r| (e, k, r))
            })?;
        self.fetched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, (engine.to_string(), k, id));
        if let Some(packed) = serde_json::to_vec(&value).ok().and_then(|j| deflate(&j)) {
            self.write(key, packed);
        }
        Some(value)
    }

    /// Store a value (errors are ignored: the cache is an accelerator only); a shared kind goes to
    /// the relay as well.
    pub fn put(&self, payload: &Value, value: &Value) {
        let Ok(json) = serde_json::to_vec(value) else {
            return;
        };
        let key = key_bytes(payload);
        if let Some(packed) = deflate(&json) {
            self.write(key, packed);
        }
        if let Some(online) = &self.online
            && crate::online_cache::Online::shares(payload)
        {
            online.submit(engine_fingerprint(), &hex(&key), payload, value);
        }
    }

    /// Drops an entry whose exact replay failed; an answer of the relay is reported to it.
    pub fn remove(&self, payload: &Value) {
        let key = key_bytes(payload);
        let fetched = self
            .fetched
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&key);
        if let (Some(online), Some((engine, k, id))) = (&self.online, fetched) {
            online.report(&engine, &k, &id);
        }
        if self.with_store(|s| s.entries.get(&key).is_some_and(|v| !v.is_empty())) == Some(true) {
            self.write(key, Vec::new());
        }
    }

    fn write(&self, key: Key, packed: Vec<u8>) {
        let (Some(dir), Some(path)) = (self.dir.clone(), self.pack_path()) else {
            return;
        };
        let record = record(&key, &packed);
        self.with_store(|s| {
            if std::fs::create_dir_all(&dir).is_err() {
                return;
            }
            if !s.cleaned {
                s.cleaned = true;
                let keep: Vec<PathBuf> = std::iter::once(path.clone())
                    .chain(self.preds.iter().filter_map(|e| self.pack_of(e)))
                    .collect();
                remove_other_packs(&dir, &keep);
            }
            use std::io::Write;
            let written = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .and_then(|mut f| f.write_all(&record));
            if written.is_ok() {
                s.entries.insert(key, packed);
            }
        });
    }
}

fn hex(key: &Key) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of the canonical key payload.
fn key_bytes(payload: &Value) -> Key {
    let mut h = Sha256::new();
    h.update(canonical_json(payload).as_bytes());
    h.finalize()
}

/// Deletes the pack files of other engines in `dir` (they can never hit), but those in `keep` (this
/// engine's and its predecessors').
fn remove_other_packs(dir: &Path, keep: &[PathBuf]) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !keep.contains(&e.path()) && name.starts_with("results-v") && name.ends_with(".pack") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn crc(key: &Key, packed: &[u8]) -> u32 {
    let mut c = flate2::Crc::new();
    c.update(key);
    c.update(packed);
    c.sum()
}

/// One record: magic, LEB128 length of the rest, key, CRC-32, compressed value.
fn record(key: &Key, packed: &[u8]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    let mut n = 36 + packed.len();
    while n >= 0x80 {
        out.push((n & 0x7f) as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend_from_slice(key);
    out.extend_from_slice(&crc(key, packed).to_le_bytes());
    out.extend_from_slice(packed);
    out
}

/// The records of a pack file (the last one of a key counts).  Damaged bytes are skipped up to the
/// next record that checks out.
fn read_pack(bytes: &[u8]) -> HashMap<Key, Vec<u8>> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i < bytes.len() {
        match parse_record(&bytes[i..]) {
            Some((len, key, packed)) => {
                out.insert(key, packed.to_vec());
                i += len;
            }
            None => i += 1,
        }
    }
    out
}

/// The record at the start of `b`: its length, key and compressed value.
fn parse_record(b: &[u8]) -> Option<(usize, Key, &[u8])> {
    if b.get(..2)? != MAGIC {
        return None;
    }
    let (mut n, mut i) = (0usize, 2);
    for shift in (0..28).step_by(7) {
        let byte = *b.get(i)?;
        i += 1;
        n |= ((byte & 0x7f) as usize) << shift;
        if byte & 0x80 == 0 {
            let body = b.get(i..i + n)?;
            let key: Key = body.get(..32)?.try_into().ok()?;
            let stored = u32::from_le_bytes(body.get(32..36)?.try_into().ok()?);
            let packed = &body[36..];
            return (crc(&key, packed) == stored).then_some((i + n, key, packed));
        }
    }
    None
}

fn deflate(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::{Compress, Compression, FlushCompress, Status};
    let mut c = Compress::new(Compression::best(), false);
    c.set_dictionary(DICTIONARY).ok()?;
    let mut out = Vec::with_capacity(data.len() / 2 + 64);
    loop {
        let read = c.total_in() as usize;
        match c
            .compress_vec(&data[read..], &mut out, FlushCompress::Finish)
            .ok()?
        {
            Status::StreamEnd => return Some(out),
            _ => out.reserve(out.capacity()),
        }
    }
}

fn inflate(packed: &[u8]) -> Option<Vec<u8>> {
    use flate2::{Decompress, FlushDecompress, Status};
    let mut d = Decompress::new(false);
    d.set_dictionary(DICTIONARY).ok()?;
    let mut out = Vec::with_capacity(packed.len() * 4 + 64);
    loop {
        let before = (d.total_in(), d.total_out());
        let read = before.0 as usize;
        match d
            .decompress_vec(&packed[read..], &mut out, FlushDecompress::Finish)
            .ok()?
        {
            Status::StreamEnd => return Some(out),
            _ if out.len() == out.capacity() => out.reserve(out.capacity()),
            // room left but no progress: the data ends early
            _ if (d.total_in(), d.total_out()) == before => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "../engine_scope.rs"]
mod engine_scope;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys_and_round_trips_floats() {
        let v = json!({"b": [1, {"z": 0.1, "a": 7.206859588623047}], "a": null});
        assert_eq!(
            canonical_json(&v),
            r#"{"a":null,"b":[1,{"a":7.206859588623047,"z":0.1}]}"#
        );
        let back: Value = serde_json::from_str(&canonical_json(&v)).unwrap();
        assert_eq!(back, v);
    }

    /// Cars of one performance share entries: the request's car name is not part of the key, and a
    /// hit is renamed to the requesting car.
    #[test]
    fn twins_share_keys() {
        let k = |car: &str| {
            key_of(&key_payload(
                "fixed",
                "perf",
                SHARED_CAR,
                &json!({"car": car, "goal": "quarter_mile"}),
                None,
            ))
        };
        assert_eq!(k("A_2024"), k("B_2024"));
        let cold = |crdb: &str| {
            key_of(&key_payload(
                "cold",
                "p",
                SHARED_CAR,
                &json!({"crdb": crdb}),
                None,
            ))
        };
        assert_eq!(cold("A"), cold("B"));
        let hit =
            json!({"car": "A_2024", "value": 1.5, "setup": {"car": "A_2024"}, "note": "A_2024x"});
        assert_eq!(
            for_car(hit.clone(), "B_2024"),
            json!({"car": "B_2024", "value": 1.5, "setup": {"car": "B_2024"}, "note": "A_2024x"})
        );
        assert_eq!(for_car(hit.clone(), "A_2024"), hit);
    }

    #[test]
    fn key_depends_on_every_component() {
        let r = json!({"car": "X", "goal": "quarter_mile"});
        let base = key_of(&key_payload("search", "d", "c", &r, None));
        assert_ne!(base, key_of(&key_payload("fixed", "d", "c", &r, None)));
        assert_ne!(base, key_of(&key_payload("search", "d2", "c", &r, None)));
        assert_ne!(base, key_of(&key_payload("search", "d", "c2", &r, None)));
        // the 30 FPS input phases are cached apart from 60 FPS and from each other
        assert_ne!(base, key_of(&key_payload("search", "d", "c", &r, Some(1))));
        assert_ne!(
            key_of(&key_payload("search", "d", "c", &r, Some(0))),
            key_of(&key_payload("search", "d", "c", &r, Some(1)))
        );
        assert_ne!(
            base,
            key_of(&key_payload(
                "search",
                "d",
                "c",
                &json!({"car": "X", "goal": "half_mile"}),
                None
            ))
        );
        assert_eq!(
            base,
            key_of(&key_payload(
                "search",
                "d",
                "c",
                &json!({"goal": "quarter_mile", "car": "X"}),
                None
            ))
        );
        assert_eq!(engine_fingerprint().len(), 64);
        assert_eq!(
            key_payload("search", "d", "c", &r, None)["schema"],
            json!(CACHE_SCHEMA)
        );
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("csr2-cache-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn predecessor_entries_carry_over() {
        // an earlier engine with the same simulation wrote two entries and removed none
        const OLD: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let dir = temp_dir("preds");
        std::fs::create_dir_all(&dir).unwrap();
        let p = key_payload("search", "d", "c", &json!({"goal": "quarter_mile"}), None);
        let q = key_payload("search", "d", "c", &json!({"goal": "half_mile"}), None);
        let r = key_payload("search", "d2", "c", &json!({"goal": "half_mile"}), None);
        let mut old_pack = Vec::new();
        for (payload, v) in [(&p, json!({"value": 1})), (&q, json!({"value": 2}))] {
            let k = ResultCache::key_under(payload, OLD);
            old_pack.extend(record(&k, &deflate(v.to_string().as_bytes()).unwrap()));
        }
        let old_path = dir.join(format!("{PACK_PREFIX}{}.pack", &OLD[..16]));
        std::fs::write(&old_path, &old_pack).unwrap();
        let other = dir.join(format!("{PACK_PREFIX}fedcba9876543210.pack"));
        std::fs::write(&other, b"x").unwrap();
        // without the pair listed: nothing carries over
        assert!(ResultCache::new(&dir).get(&p).is_none());
        let with = || {
            let mut c = ResultCache::new(&dir);
            c.preds = &[OLD];
            c
        };
        let cache = with();
        assert_eq!(cache.get(&p), Some(json!({"value": 1})));
        assert!(cache.get(&r).is_none());
        // the hit is now stored under this engine's key; the predecessor's pack stays, other
        // engines' packs go
        assert_eq!(ResultCache::new(&dir).get(&p), Some(json!({"value": 1})));
        assert!(old_path.exists() && !other.exists());
        // a removed entry (failed replay) is not taken from the predecessor again
        cache.remove(&p);
        assert!(with().get(&p).is_none());
        assert_eq!(with().get(&q), Some(json!({"value": 2})));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_roundtrip_and_integrity() {
        let dir = temp_dir("store");
        let cache = ResultCache::new(&dir);
        let p = key_payload("search", "d", "c", &json!({"goal": "quarter_mile"}), None);
        let q = key_payload("search", "d", "c", &json!({"goal": "half_mile"}), None);
        assert!(cache.get(&p).is_none());
        let value = json!({"value": 12.12601089477539, "tune": [4.059999942779541, 0.8, 0.55]});
        cache.put(&p, &value);
        cache.put(&q, &json!({"value": 1}));
        assert_eq!(cache.get(&p), Some(value.clone()));
        // a new process reads the same entries back from the file
        assert_eq!(ResultCache::new(&dir).get(&p), Some(value.clone()));
        assert_eq!(ResultCache::new(&dir).get(&q), Some(json!({"value": 1})));
        // the last record of a key counts; a removal is a record too
        cache.put(&p, &json!({"value": 2}));
        assert_eq!(ResultCache::new(&dir).get(&p), Some(json!({"value": 2})));
        cache.remove(&p);
        assert!(cache.get(&p).is_none());
        assert!(ResultCache::new(&dir).get(&p).is_none());
        cache.put(&p, &value);
        let path = cache.pack_path().unwrap();
        let good = std::fs::read(&path).unwrap();
        // a damaged byte in the last record: that record is rejected, the others stay
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 3] ^= 0x40;
        std::fs::write(&path, &bad).unwrap();
        // (its last intact record is the removal)
        assert!(ResultCache::new(&dir).get(&p).is_none());
        assert_eq!(ResultCache::new(&dir).get(&q), Some(json!({"value": 1})));
        // a write cut off by a crash, then later appends: only the cut record is lost
        let mut torn = good[..good.len() - 5].to_vec();
        torn.extend_from_slice(&record(&key_bytes(&q), &deflate(b"{\"value\":3}").unwrap()));
        std::fs::write(&path, &torn).unwrap();
        let fresh = ResultCache::new(&dir);
        assert_eq!(fresh.get(&q), Some(json!({"value": 3})));
        assert!(fresh.get(&p).is_none());
        assert!(ResultCache::disabled().get(&p).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_write_removes_the_files_of_other_engines() {
        let dir = temp_dir("engines");
        std::fs::create_dir_all(&dir).unwrap();
        let other = dir.join("results-v2-0123456789abcdef.pack");
        std::fs::write(&other, b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let cache = ResultCache::new(&dir);
        let p = key_payload("cold", "d", "c", &json!({}), None);
        assert!(cache.get(&p).is_none());
        assert!(other.exists(), "reading leaves other files alone");
        cache.put(&p, &json!({"value": 1}));
        assert!(!other.exists());
        assert!(dir.join("notes.txt").exists());
        assert!(cache.pack_path().unwrap().exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The dictionary is part of the file format (`results-v2-`).
    #[test]
    fn dictionary_is_fixed() {
        assert_eq!(
            sha256_hex(DICTIONARY),
            "919c466fb951ff863ee3aadc00463c6124e4cd7150ab490942be43cd1dd6d853"
        );
        let v = serde_json::to_vec(&json!({"a": [1.5, "x"]})).unwrap();
        assert_eq!(inflate(&deflate(&v).unwrap()).unwrap(), v);
        assert!(inflate(&deflate(&v).unwrap()[..3]).is_none());
    }

    /// The engine fingerprint covers every file that can change a result: a file outside it
    /// (`engine_scope.rs`) may be used by the simulation only for what cannot (keys, data
    /// fingerprint, thread count, diagnostics), and the simulation uses no crate outside
    /// `SIM_DEPS`.
    #[test]
    fn engine_fingerprint_covers_the_simulation() {
        use super::engine_scope;
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let manifest = std::fs::read_to_string(src.join("../Cargo.toml")).unwrap();
        let other_crates: Vec<String> = manifest
            .split("[dependencies]")
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| !l.trim_start().starts_with('['))
            .filter_map(|l| l.split('=').next())
            .map(|d| d.trim().replace('-', "_"))
            .filter(|d| !d.is_empty() && !d.starts_with('#'))
            .filter(|d| !engine_scope::SIM_DEPS.contains(&d.as_str()))
            .collect();
        assert!(other_crates.contains(&"flate2".to_string()));
        // modules outside the fingerprint and what the simulation may use them for
        let allowed = ["result_cache", "sha256", "cpu", "trace"];
        let mut checked = 0;
        for e in std::fs::read_dir(&src).unwrap().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".rs") || engine_scope::not_simulation(&name) {
                continue;
            }
            let text = std::fs::read_to_string(e.path()).unwrap();
            let code = text.split("#[cfg(test)]").next().unwrap();
            for module in engine_scope::NOT_SIMULATION {
                let m = module.trim_end_matches(".rs");
                if m.ends_with('/') || allowed.contains(&m) {
                    continue;
                }
                assert!(
                    !code.contains(&format!("crate::{m}::")),
                    "{name} uses {m}, which is outside the engine fingerprint"
                );
            }
            for c in &other_crates {
                assert!(
                    !code.contains(&format!("{c}::")),
                    "{name} uses the crate {c}: add it to SIM_DEPS"
                );
            }
            checked += 1;
        }
        assert!(checked >= 25, "{checked}");
        assert_eq!(
            env!("CSR2_ENGINE_FINGERPRINT_FILES")
                .parse::<usize>()
                .unwrap(),
            checked
        );
    }
}

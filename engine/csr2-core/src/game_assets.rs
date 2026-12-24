//! Game-asset updater (2026-10-01ba): Rust port of the `nmcdn.py` downloader plus the
//! `extract_carmeta.py` / `fusion_capability.py` extraction that produced `data/out`.
//!
//! * ASTC bundles (CarMetadata = car database, Localisation_EN = names) come from the CSR2 CDN
//!   asset catalogue; metadata blocks (`*.meta`) from the brewster metadata service.
//! * HTTPS goes through the system `curl` (Windows 10+, macOS and Linux ship it): the engine
//!   stays dependency-free.
//! * Everything is staged and validated first; the live data is replaced only when the new data
//!   parses, so a failed or partial update never breaks the optimizer.
//! * Car names (`TEXT_CAR_<crdb>_SHORT|MEDIUM|LONG`) are extracted to `assets/car_names.json`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::unity;

pub const META_FILES: [&str; 7] = [
    "CarFusionProfileData",
    "CarFusionData",
    "CarTuningData",
    "PhysicsMetadata",
    "CarMilestoneData",
    "CarPricing",
    "AftermarketConfig",
];
/// Optional blocks (2026-10-14): the 6.8.0 track-condition physics (`track_conditions`), and
/// (2026-11-28) the career and Elite Crew Battle tables that name the high-stakes prize cars
/// (`prize_cars`); (2026-12-23) the cars new in a version (`new_cars`).  They are requested after the required ones; a missing or refused block only
/// leaves the built-in 6.8.0 copies in use, it never fails an update.
pub const OPTIONAL_META_FILES: [&str; 6] = [
    "TrackConditions",
    "TrackConditionDebuffStatsConfig",
    "HypermodConfig",
    "CareerRaceEvents",
    "ECBConfig",
    crate::new_cars::BLOCK,
];
fn all_meta_files() -> impl Iterator<Item = &'static str> {
    META_FILES.into_iter().chain(OPTIONAL_META_FILES)
}
pub const CAR_BUNDLE: &str = "CarMetadata";
pub const NAMES_BUNDLE: &str = "Localisation_EN";

const VERSION_URL: &str = "https://csr2.cdn.zynga.com/asset_database_{release}.version";
const DATABASE_URL: &str = "https://csr2.cdn.zynga.com/asset_database.{db}.json";
const ASTC_URL: &str = "https://csr2.cdn.zynga.com/ANDROID/ASTC/{asset}.ASTC.{version}";
const METADATA_URL: &str = "https://csr2-production2-metadata.core.nmgx.co.uk/brewster/v5.php";
const METADATA_USER_AGENT: &str =
    "Dalvik/2.1.0 (Linux; U; Android 13; SM-G991B Build/TP1A.220624.014)";

/// Why the metadata step did not run (and what to do about it).
pub const NO_PLAYER_ID: &str = "no Player ID (ZID) set: the game metadata service needs your CSR2 Player ID; enter it in the launcher window";

/// Updater configuration (`assets` object of motion_csr.json).
#[derive(Clone, Debug)]
pub struct AssetConfig {
    pub auto_update: bool,
    pub branch_url: String,
    pub branch: String,
    /// Game version for the metadata service, instead of the Google Play version
    /// (`versions_url`); None = automatic.
    pub release: Option<String>,
    /// The Google Play version of CSR2 (2026-12-21): `{"play": {"version": "6.9.2", ...}}`,
    /// published by the repository's "Game versions" workflow (tools/game_versions/check.py).
    pub versions_url: String,
    /// Community world records (2026-10-10): a JSON list of rows with "DB Name", "WR-DRIVER",
    /// "WR-BEST ET", "SHIFT Links" and "WR Addon", shown with the result in the web UI.
    pub records_url: String,
    /// The user's CSR2 Player ID (2026-12-18), the game's "ZID": the metadata service answers
    /// only requests that carry one.  Empty until the user enters it (launcher window, console,
    /// `--player-id`; the Android app asks for it at its first start), and kept only once
    /// `verify_player_id` has downloaded the metadata with it; without it the metadata step is
    /// skipped and the installed metadata stays.  Digits only (`normalize_player_id`).  Never
    /// shown in the web UI or sent by the API (screen recordings).
    pub player_id: String,
}

/// A Player ID as typed or pasted: spaces and a leading "ZID" / "Player ID" label (with ':', '='
/// or '#') are dropped; what is left must be 5 to 20 digits.  "" stays "" (not set).
pub fn normalize_player_id(text: &str) -> Result<String, String> {
    let mut t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = t.to_ascii_lowercase();
    for label in ["playerid", "player-id", "player_id", "zid"] {
        if lower.starts_with(label) {
            t = t[label.len()..].to_string();
            break;
        }
    }
    let t = t.trim_start_matches([':', '=', '#']);
    if t.is_empty() {
        return Ok(String::new());
    }
    if t.len() < 5 || t.len() > 20 || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err("a Player ID (ZID) is a number of 5 to 20 digits".into());
    }
    Ok(t.to_string())
}

/// CSR2's Google Play version, published hourly by the repository's "Game versions" workflow.
pub const VERSIONS_URL: &str =
    "https://raw.githubusercontent.com/Nitro4CSR/MotionCSR/game-versions/game_versions.json";

/// The community world-record list (CSR2WorldRecordsDB).
pub const RECORDS_URL: &str =
    "https://raw.githubusercontent.com/Nitro4CSR/CSR2WorldRecordsDB/main/JessWR.json";

impl Default for AssetConfig {
    fn default() -> Self {
        Self {
            auto_update: true,
            branch_url: "https://pastebin.ai/raw/dKw3tOpc7".into(),
            branch: "6_9_2_Release".into(),
            release: None,
            versions_url: VERSIONS_URL.into(),
            records_url: RECORDS_URL.into(),
            player_id: String::new(),
        }
    }
}

impl AssetConfig {
    pub fn from_json(v: Option<&Value>) -> Self {
        let d = Self::default();
        let Some(v) = v else { return d };
        Self {
            auto_update: v
                .get("auto_update")
                .and_then(Value::as_bool)
                .unwrap_or(d.auto_update),
            branch_url: v
                .get("branch_url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(d.branch_url),
            branch: v
                .get("branch")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(d.branch),
            release: v
                .get("release")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            versions_url: v
                .get("versions_url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(d.versions_url),
            records_url: v
                .get("records_url")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(d.records_url),
            // an invalid stored value counts as not set (the launcher asks again)
            player_id: v
                .get("player_id")
                .and_then(Value::as_str)
                .and_then(|t| normalize_player_id(t).ok())
                .unwrap_or_default(),
        }
    }
    pub fn to_json(&self) -> Value {
        json!({"auto_update": self.auto_update, "branch_url": self.branch_url, "branch": self.branch,
               "release": self.release, "versions_url": self.versions_url, "records_url": self.records_url,
               "player_id": self.player_id})
    }
}

/// Required runtime data lives in the data folder's `data/` directory (`project_paths`).
#[derive(Clone, Debug)]
pub struct DataDirs {
    pub out: PathBuf,
    pub meta: PathBuf,
    pub assets: PathBuf,
}

impl DataDirs {
    pub fn resolve(workdir: &Path) -> Self {
        let out = workdir.join("data").join("out");
        let meta = workdir.join("data").join("metadata");
        let real_out = fs::canonicalize(&out).unwrap_or_else(|_| out.clone());
        let assets = real_out
            .parent()
            .map(|p| p.join("assets"))
            .unwrap_or_else(|| workdir.join("assets"));
        Self { out, meta, assets }
    }
    fn state_path(&self) -> PathBuf {
        self.assets.join("asset_state.json")
    }
    pub fn names_path(&self) -> PathBuf {
        self.assets.join("car_names.json")
    }
    pub fn records_path(&self) -> PathBuf {
        self.assets.join("world_records.json")
    }
    pub fn bundle_path(&self, name: &str) -> PathBuf {
        self.assets.join(format!("{name}.ASTC"))
    }
    /// A bundle of a stage other than current (`assets/<stage>/<name>.ASTC`).
    pub fn stage_bundle_path(&self, stage: &str, name: &str) -> PathBuf {
        self.assets.join(stage).join(format!("{name}.ASTC"))
    }
    fn has_car_data(&self) -> bool {
        self.out.join("cars").is_dir()
            && BACKUP_OUT.iter().all(|name| self.out.join(name).is_file())
    }
    pub fn has_runtime_data(&self) -> bool {
        self.has_car_data() && metadata_complete(&crate::metadata::current_dir(&self.meta))
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ------------------------------------------------------------------------------------------------
// HTTP (crate::net: curl, or the built-in client of the Android app)

/// Largest answer accepted (asset bundles are a few MB each).
const MAX_DOWNLOAD: u64 = 512 << 20;

fn http_get(url: &str, timeout_s: u32) -> Result<Vec<u8>, String> {
    crate::net::get(url, &[], timeout_s.into(), MAX_DOWNLOAD)
}

fn http_post_form(url: &str, body: &str, timeout_s: u32) -> Result<Vec<u8>, String> {
    let r = crate::net::request(
        "POST",
        url,
        &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("User-Agent", METADATA_USER_AGENT),
        ],
        Some(body.as_bytes()),
        timeout_s.into(),
        MAX_DOWNLOAD,
    )?;
    if r.ok() {
        Ok(r.body)
    } else {
        Err(format!("POST {url}: HTTP {}", r.status))
    }
}

/// The requests an update will most likely make, sent side by side at its start (2026-12-24): which
/// ones depends on the installed stages, which rarely change from one start to the next.  An answer
/// is used only for exactly the request the update then makes (the key is the whole request, so the
/// same version, block list and hashes); any other request is made as if nothing had been sent.
/// `CSR2_UPDATE_AHEAD=0` switches it off (diagnostics: same results, one request after the other).
#[derive(Default)]
struct Ahead(Mutex<HashMap<String, Sent>>);

/// A request under way, and its answer.
type Sent = std::thread::JoinHandle<Result<Vec<u8>, String>>;

impl Ahead {
    fn send(
        &self,
        key: String,
        request: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
    ) {
        self.0
            .lock()
            .unwrap()
            .entry(key)
            .or_insert_with(|| std::thread::spawn(request));
    }

    /// The answer of the request `key`, waiting for it if it is under way; else `request`'s.
    fn answer(
        &self,
        key: &str,
        request: impl FnOnce() -> Result<Vec<u8>, String>,
    ) -> Result<Vec<u8>, String> {
        let sent = self.0.lock().unwrap().remove(key);
        match sent.map(std::thread::JoinHandle::join) {
            Some(Ok(answer)) => answer,
            Some(Err(_)) | None => request(),
        }
    }

    fn send_get(&self, url: &str, timeout_s: u32) {
        if url.contains("://") {
            let u = url.to_string();
            self.send(url.to_string(), move || http_get(&u, timeout_s));
        }
    }

    fn get(&self, url: &str, timeout_s: u32) -> Result<Vec<u8>, String> {
        self.answer(url, || http_get(url, timeout_s))
    }

    fn json(&self, url: &str) -> Result<Value, String> {
        let b = self.get(url, 30)?;
        serde_json::from_slice(&b).map_err(|e| format!("{url}: invalid JSON ({e})"))
    }

    /// What an update of the installed stages asks for when no new version is out.
    fn for_update(dirs: &DataDirs, cfg: &AssetConfig, installed: &Value, force: bool) -> Self {
        let ahead = Self::default();
        if std::env::var("CSR2_UPDATE_AHEAD").is_ok_and(|v| v == "0") {
            return ahead;
        }
        ahead.send_get(&cfg.branch_url, 30);
        if cfg.release.is_none() {
            ahead.send_get(&cfg.versions_url, 30);
        }
        ahead.send_get(&cfg.records_url, 60);
        if let Some(db) = tracked(installed, "upcoming").and_then(|u| u.database) {
            ahead.send_get(&DATABASE_URL.replace("{db}", &db), 30);
        }
        let Some(current) = tracked(installed, "current") else {
            return ahead;
        };
        ahead.send_get(&VERSION_URL.replace("{release}", &current.branch), 30);
        if let Some(db) = &current.database {
            ahead.send_get(&DATABASE_URL.replace("{db}", db), 30);
        }
        if cfg.player_id.is_empty() {
            return ahead;
        }
        ahead.send_metadata(&current.metadata, &[killswitch_block()], &cfg.player_id);
        let dir = crate::metadata::current_dir(&dirs.meta);
        let hashes = installed["hashes"]["current"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for names in [&META_FILES[..], &OPTIONAL_META_FILES[..]] {
            let blocks = block_list(&dir, names, &hashes, force);
            ahead.send_metadata(&current.metadata, &blocks, &cfg.player_id);
        }
        ahead
    }

    fn send_metadata(&self, release: &str, blocks: &[String], zid: &str) {
        let (release, blocks, zid) = (release.to_string(), blocks.to_vec(), zid.to_string());
        self.send(metadata_key(&release, &blocks), move || {
            metadata_post(&release, &blocks, &zid)
        });
    }
}

/// `urllib.parse.quote(value, safe="")`.
fn quote(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

// ------------------------------------------------------------------------------------------------
// Extraction

/// `TEXT_CAR_<crdb>_SHORT|MEDIUM|LONG` from a Localisation bundle: crdb -> [short, medium, long].
pub fn car_names_from_bundle(bytes: &[u8]) -> Result<BTreeMap<String, [String; 3]>, String> {
    let objs = unity::bundle_objects(bytes)?;
    let (from, to) = objs
        .iter()
        .find_map(|(_, _, v)| {
            Some((
                v.get("TranslationsFrom")?.as_array()?,
                v.get("TranslationsTo")?.as_array()?,
            ))
        })
        .ok_or("no translation table in the localisation bundle")?;
    if from.len() != to.len() {
        return Err("translation table length mismatch".into());
    }
    let mut out: BTreeMap<String, [String; 3]> = BTreeMap::new();
    for (k, v) in from.iter().zip(to) {
        let (Some(k), Some(v)) = (k.as_str(), v.as_str()) else {
            continue;
        };
        let Some(rest) = k.strip_prefix("TEXT_CAR_") else {
            continue;
        };
        let (crdb, slot) = if let Some(c) = rest.strip_suffix("_SHORT") {
            (c, 0)
        } else if let Some(c) = rest.strip_suffix("_MEDIUM") {
            (c, 1)
        } else if let Some(c) = rest.strip_suffix("_LONG") {
            (c, 2)
        } else {
            continue;
        };
        out.entry(crdb.to_string()).or_default()[slot] =
            v.replace('\u{a0}', " ").trim().to_string();
    }
    Ok(out)
}

pub fn names_json(names: &BTreeMap<String, [String; 3]>) -> Value {
    let mut m = Map::new();
    for (k, [s, me, l]) in names {
        m.insert(k.clone(), json!({"short": s, "medium": me, "long": l}));
    }
    Value::Object(m)
}

const CURVE_REF_FIELDS: [&str; 8] = [
    "_BaseTorqueCurve",
    "_BaseTorqueCurveEV",
    "_WheelSpinGripCurve",
    "_WheelSpinGripCurveEV",
    "_RPMVsExtraWheelSpinCurve",
    "_RPMVsExtraWheelSpinCurveEV",
    "AssignedFromDataTorqueCurve",
    "AssignedFromDataTorqueCurveEV",
];

fn resolve_refs(node: &Value, curves: &HashMap<i64, Value>) -> Value {
    match node {
        Value::Object(o) => {
            let mut out = Map::new();
            for (k, v) in o {
                if CURVE_REF_FIELDS.contains(&k.as_str()) && v.get("m_PathID").is_some() {
                    let pid = v["m_PathID"].as_i64().unwrap_or(0);
                    match curves.get(&pid).filter(|_| pid != 0) {
                        Some(c) => {
                            out.insert(k.clone(), c["name"].clone());
                            out.insert(format!("{k}_id"), json!(pid.to_string()));
                        }
                        None => {
                            out.insert(k.clone(), Value::Null);
                        }
                    }
                } else if k == "m_GameObject" || k == "m_Script" || k == "m_Enabled" {
                    continue;
                } else {
                    out.insert(k.clone(), resolve_refs(v, curves));
                }
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(|x| resolve_refs(x, curves)).collect()),
        v => v.clone(),
    }
}

/// `extract_carmeta.main`: CarMetadata bundle -> (cars, curves.json, index.json).
pub struct CarData {
    pub cars: BTreeMap<String, Value>,
    pub curves: Value,
    pub index: Value,
}

pub fn extract_car_data(bytes: &[u8]) -> Result<CarData, String> {
    let objs = unity::bundle_objects(bytes)?;
    let mut curves: HashMap<i64, Value> = HashMap::new();
    let mut curve_order: Vec<i64> = Vec::new();
    for (pid, _, d) in &objs {
        if let Some(ac) = d.get("animationCurve") {
            let keys: Vec<Value> = ac["m_Curve"]
                .as_array()
                .map(|a| {
                    a.iter().map(|k| json!({
                "t": k["time"], "v": k["value"], "in": k["inSlope"], "out": k["outSlope"],
                "iw": k.get("inWeight").cloned().unwrap_or(json!(1.0 / 3.0)),
                "ow": k.get("outWeight").cloned().unwrap_or(json!(1.0 / 3.0)),
                "wm": k.get("weightedMode").cloned().unwrap_or(json!(0)),
            })).collect()
                })
                .unwrap_or_default();
            curves.insert(
                *pid,
                json!({
                    "name": d.get("m_Name").cloned().unwrap_or(json!("")), "keys": keys,
                    "preInfinity": ac.get("m_PreInfinity").cloned().unwrap_or(json!(0)),
                    "postInfinity": ac.get("m_PostInfinity").cloned().unwrap_or(json!(0)),
                }),
            );
            curve_order.push(*pid);
        }
    }
    let mut cars = BTreeMap::new();
    let mut index = Map::new();
    for (pid, _, d) in &objs {
        if d.get("animationCurve").is_some() || d.get("BaseEngineData").is_none() {
            continue;
        }
        let mut rec = resolve_refs(d, &curves);
        let key = rec
            .get("Key")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| rec.get("m_Name").and_then(Value::as_str))
            .unwrap_or("")
            .to_string();
        if key.is_empty() {
            continue;
        }
        if let Some(o) = rec.as_object_mut() {
            o.insert("_pathId".into(), json!(pid.to_string()));
        }
        let g = |k: &str| rec.get(k).cloned().unwrap_or(Value::Null);
        index.insert(key.clone(), json!({
            "name": g("m_Name"), "tier": g("BaseCarTier"), "pp": g("BasePerformanceIndex"), "bhp": g("FlyWheelPower"),
            "driveType": g("DriveType"), "manufacturer": g("ManufacturerName"), "isEV": g("IsEVCar"),
            "isTuner": g("IsTunerStarsCar"),
            "upgrades": rec.get("AvailableUpgradeData").and_then(Value::as_array).map_or(0, Vec::len),
            "redline": g("BaseRedlineRPM"), "launchRPM": g("OptimalLaunchRPM"),
            "gears": rec.get("BaseGearBoxData").and_then(|b| b.get("GearRatios")).and_then(Value::as_array).map_or(0, Vec::len),
        }));
        cars.insert(key, rec);
    }
    if cars.len() < 100 {
        return Err(format!(
            "car database looks incomplete ({} cars)",
            cars.len()
        ));
    }
    let mut cm = Map::new();
    for pid in curve_order {
        cm.insert(pid.to_string(), curves[&pid].clone());
    }
    Ok(CarData {
        cars,
        curves: Value::Object(cm),
        index: Value::Object(index),
    })
}

fn meta_root(meta_dir: &Path, name: &str) -> Result<Value, String> {
    let v = crate::metadata::load(meta_dir, name)?;
    v.get(name)
        .cloned()
        .ok_or_else(|| format!("{name}.meta: missing root key"))
}

/// `fusion_capability.build`: per-car fusion profile data (the engine reads `fpin`).
pub fn fusion_capability(meta_dir: &Path, index: &Value) -> Result<Value, String> {
    let profiles = meta_root(meta_dir, "CarFusionProfileData")?;
    let pricing = meta_root(meta_dir, "CarPricing")?;
    let mut milestones = meta_root(meta_dir, "CarMilestoneData")?;
    crate::event_milestones::merge(&mut milestones);
    let mut prof: HashMap<i64, &Value> = HashMap::new();
    for p in profiles["CarFusionProfiles"]
        .as_array()
        .ok_or("CarFusionProfiles missing")?
    {
        if let Some(i) = p["ProfileIndex"].as_i64() {
            prof.insert(i, p);
        }
    }
    let chain = |base: i64| -> Vec<i64> {
        let mut out = vec![base];
        let mut seen: BTreeSet<i64> = BTreeSet::from([base]);
        let mut cur = base;
        loop {
            let nxt = prof
                .get(&cur)
                .and_then(|p| p.get("UpgradeToIndex"))
                .and_then(Value::as_i64);
            match nxt {
                Some(n) if n >= 0 && !seen.contains(&n) => {
                    out.push(n);
                    seen.insert(n);
                    cur = n;
                }
                _ => return out,
            }
        }
    };
    let total_slots = |p: i64, tier: i64| -> Value {
        let Some(pr) = prof.get(&p) else {
            return Value::Null;
        };
        let mut n = 0usize;
        for part in pr["Parts"].as_array().into_iter().flatten() {
            let tiers = part["Tiers"].as_array();
            let Some(t) = tiers.and_then(|t| t.get(tier as usize)) else {
                return Value::Null;
            };
            for s in t["Stages"].as_array().into_iter().flatten() {
                n += s["Slots"].as_array().map_or(0, Vec::len);
            }
        }
        json!(n)
    };
    let mut grants: HashMap<String, i64> = HashMap::new();
    for s in milestones["Schemes"].as_array().into_iter().flatten() {
        let mut c = 0i64;
        for ms in s["Milestones"].as_array().into_iter().flatten() {
            for r in ms["Rewards"].as_array().into_iter().flatten() {
                if r["RewardInfo"]["rewardType"].as_i64() == Some(25) {
                    c += r.get("Quantity").and_then(Value::as_i64).unwrap_or(1);
                }
            }
        }
        if let Some(id) = s["SchemeID"].as_str() {
            grants.insert(id.to_string(), c);
        }
    }
    let mut out = Map::new();
    for e in pricing["pricingList"]
        .as_array()
        .ok_or("pricingList missing")?
    {
        let Some(key) = e["id"].as_str() else {
            continue;
        };
        let Some(car) = index.get(key) else { continue };
        let tier = car["tier"].as_i64();
        let fpin = e
            .get("specialFusingSlotProfileIndex")
            .and_then(Value::as_i64);
        let scheme = e.get("SchemeID").and_then(Value::as_str);
        let ch = fpin.map(chain).unwrap_or_default();
        let usable: Vec<i64> = if scheme.is_some() {
            ch.clone()
        } else {
            ch.iter().take(1).copied().collect()
        };
        out.insert(key.to_string(), json!({
            "fpin": fpin, "rarity": e.get("specialRarity"), "superRare": e.get("SuperRare"),
            "tier": tier.map(|t| t + 1), "schemeId": scheme, "eliteCapable": scheme.is_some(),
            "profileChain": ch, "usableProfiles": usable, "maxEliteLevels": (usable.len() as i64 - 1).max(0),
            "slotsByEliteLevel": tier.map(|t| usable.iter().map(|&p| total_slots(p, t)).collect::<Vec<_>>()),
            "schemeFusionProfileGrants": scheme.map_or(0, |s| grants.get(s).copied().unwrap_or(0)),
        }));
    }
    Ok(Value::Object(out))
}

// ------------------------------------------------------------------------------------------------
// Update

#[derive(Default, Debug)]
pub struct UpdateReport {
    pub log: Vec<String>,
    pub bundles_updated: Vec<String>,
    pub metadata_updated: Vec<String>,
    pub cars_added: Vec<String>,
    pub cars_removed: Vec<String>,
    /// cars the new bundle dropped but the metadata still lists: kept from the previous data
    pub cars_retained: Vec<String>,
    pub cars_changed: usize,
    /// cars in the car database without game metadata (no CarPricing row): incomplete data
    pub cars_incomplete: Vec<String>,
    pub data_changed: bool,
    /// car names or world records changed (the car list shows them; no simulation data)
    pub list_changed: bool,
    pub errors: Vec<String>,
}

impl UpdateReport {
    pub fn to_json(&self) -> Value {
        json!({
            "bundles_updated": self.bundles_updated, "metadata_updated": self.metadata_updated,
            "cars_added": self.cars_added, "cars_removed": self.cars_removed, "cars_retained": self.cars_retained, "cars_changed": self.cars_changed, "cars_incomplete": self.cars_incomplete,
            "data_changed": self.data_changed, "errors": self.errors, "log": self.log, "time": now_unix(),
        })
    }
}

fn read_state(d: &DataDirs) -> Value {
    fs::read_to_string(d.state_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    fs::write(&tmp, bytes).map_err(|e| format!("{}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn derive_release(branch: &str) -> String {
    let nums: Vec<&str> = branch
        .split('_')
        .take_while(|p| p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty())
        .collect();
    if nums.is_empty() {
        "6.7.0".into()
    } else {
        nums.join(".")
    }
}

/// `product_version` of an asset database (`[{"version", "product_version", "branch_name", ...},
/// [entries...]]`): the game release whose bundles the database lists.
fn catalogue_product_version(cat: &Value) -> Option<String> {
    cat.get(0)?
        .get("product_version")?
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Cars of the installed car database (`index.json`, with the fallback cars of the data mode)
/// that no metadata stage prices: their stars, E.C. levels, fusion profiles and pricing-dependent
/// values are missing until their metadata arrives.  Sorted.
fn cars_without_metadata(dirs: &DataDirs) -> Vec<String> {
    let Ok(index) =
        crate::car_fallback::effective_index(&dirs.out, crate::metadata::data_mode(&dirs.meta))
    else {
        return Vec::new();
    };
    let priced: HashSet<String> = crate::metadata::load(&dirs.meta, "CarPricing")
        .ok()
        .and_then(|v| v["CarPricing"]["pricingList"].as_array().cloned())
        .into_iter()
        .flatten()
        .filter(|r| r.get("garageCash").is_some())
        .filter_map(|r| r["id"].as_str().map(str::to_string))
        .collect();
    missing_metadata(index.keys().map(String::as_str), &priced)
}

fn missing_metadata<'a>(
    cars: impl Iterator<Item = &'a str>,
    priced: &HashSet<String>,
) -> Vec<String> {
    let mut out: Vec<String> = cars
        .filter(|c| !priced.contains(*c))
        .map(str::to_string)
        .collect();
    out.sort();
    out
}

/// Release pointer: {"version": "35439", "product_version": "6.9.1", "branch_name": "6_9_1_Release", ...}.
/// Returns (branch, product version = game version, asset-database version).
fn fetch_branch(
    cfg: &AssetConfig,
    ahead: &Ahead,
    log: &mut Vec<String>,
) -> (String, Option<String>, Option<String>) {
    let text = |v: &Value, k: &str| {
        v.get(k)
            .map(|x| {
                x.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| x.to_string())
            })
            .filter(|s| !s.is_empty() && s != "null")
    };
    match ahead.json(&cfg.branch_url) {
        Ok(v) => match text(&v, "branch_name") {
            Some(b) => return (b, text(&v, "product_version"), text(&v, "version")),
            None => {
                log.push("release service gave no branch_name; using the configured branch".into())
            }
        },
        Err(e) => log.push(format!(
            "release lookup failed ({e}); using the configured branch"
        )),
    }
    (cfg.branch.clone(), None, None)
}

/// A Player ID counts only once the metadata service has delivered the complete required metadata
/// for it (2026-12-18): one download of the seven required blocks into a scratch folder beside the
/// data (removed again), for the installed current release, else its fallback (a release the
/// service no longer serves is not the ID's fault).  Returns the release that answered.  The
/// Android app checks the same way in Java (PlayerId.java): keep the two in step.
pub fn verify_player_id(dirs: &DataDirs, cfg: &AssetConfig, id: &str) -> Result<String, String> {
    let id = normalize_player_id(id)?;
    if id.is_empty() {
        return Err("no Player ID entered".into());
    }
    let installed = crate::metadata::versions(&dirs.meta).ok();
    let mut releases: Vec<String> = Vec::new();
    for r in [
        cfg.release.clone(),
        installed
            .as_ref()
            .and_then(|v| v["current"].as_str().map(str::to_string)),
        installed
            .as_ref()
            .and_then(|v| v["fallback"].as_str().map(str::to_string)),
        Some(derive_release(&cfg.branch)),
    ]
    .into_iter()
    .flatten()
    {
        if !releases.contains(&r) {
            releases.push(r);
        }
    }
    let dir = dirs.assets.join("player-id-check");
    let mut last = String::new();
    for release in releases.iter().take(2) {
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut hashes = serde_json::Map::new();
        let r = fetch_blocks(
            &dir,
            release,
            &META_FILES,
            &mut hashes,
            true,
            &id,
            &Ahead::default(),
        );
        let complete = metadata_complete(&dir);
        let _ = fs::remove_dir_all(&dir);
        match r {
            Ok(()) if complete => return Ok(release.clone()),
            Ok(()) => {
                last = format!(
                    "{release}: the metadata service did not return the game metadata for this Player ID"
                )
            }
            Err(e) => last = e,
        }
    }
    Err(format!(
        "the game metadata could not be downloaded with this Player ID ({last})"
    ))
}

fn metadata_complete(dir: &Path) -> bool {
    META_FILES.iter().all(|name| {
        crate::metadata::read(&dir.join(format!("{name}.meta")))
            .is_ok_and(|v| v.get(*name).is_some_and(Value::is_object))
    })
}

fn copy_metadata_tree(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    if !from.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(from).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        if kind.is_dir() {
            copy_metadata_tree(&entry.path(), &to.join(entry.file_name()))?;
        } else if kind.is_file() {
            fs::copy(entry.path(), to.join(entry.file_name())).map_err(|e| e.to_string())?;
        } else {
            return Err("metadata tree contains a symlink or unsupported file".into());
        }
    }
    Ok(())
}

/// Put the tree `from` in place of `to`.  `from` is moved (a rename, where the file system allows
/// it; else its files are linked or copied), so it is not used afterwards: a staged update or a
/// backup.
fn replace_metadata(from: &Path, to: &Path) -> Result<(), String> {
    if to.exists() {
        fs::remove_dir_all(to).map_err(|e| e.to_string())?;
    }
    if fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_metadata_tree(from, to)
}

struct StagedMetadata {
    path: PathBuf,
    changed: Vec<String>,
}

/// The tracker's hash of a block its version's metadata does not have, so it is not asked for again.
const NOT_SERVED: &str = "-";

/// Give a staged stage that lacks the new-cars list its version's (2026-12-23).  Only the fallback
/// can lack it: it carries over from the installed data without a download, and installations
/// from before the list was used do not have it.  A failure only leaves the list out.
fn fill_new_cars(
    staged: &mut StagedMetadata,
    fetch: &mut impl FnMut(&Path, &str, &mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    const NAME: &str = crate::new_cars::BLOCK;
    let tracker = staged.path.join(crate::metadata::TRACKER);
    let mut v = crate::metadata::read(&tracker)?;
    let mut touched = false;
    for stage in crate::metadata::STAGES {
        let dir = staged.path.join(stage);
        let Some(spec) = tracked(&v, stage) else {
            continue;
        };
        if dir.join(format!("{NAME}.meta")).exists() || v["hashes"][stage][NAME] == NOT_SERVED {
            continue;
        }
        let mut hashes = v["hashes"][stage].as_object().cloned().unwrap_or_default();
        hashes.remove(NAME);
        match fetch(&dir, &spec.metadata, &mut hashes) {
            Ok(()) if hashes.contains_key(NAME) => {
                staged.changed.push(format!("{stage}/{NAME}.meta"));
            }
            Err(e) if !e.contains("not served") => continue, // asked again at the next update
            _ => {
                hashes.insert(NAME.into(), json!(NOT_SERVED));
            }
        }
        v["hashes"][stage] = Value::Object(hashes);
        touched = true;
    }
    if touched {
        let text = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
        fs::write(&tracker, text).map_err(|e| e.to_string())?;
        if !staged.changed.iter().any(|c| c == crate::metadata::TRACKER) {
            staged.changed.push(crate::metadata::TRACKER.into());
        }
    }
    Ok(())
}

fn download_metadata(
    dir: &Path,
    release: &str,
    hashes: Value,
    force: bool,
    zid: &str,
    ahead: &Ahead,
) -> Result<Value, String> {
    let mut hashes = hashes.as_object().cloned().unwrap_or_default();
    // Optional blocks in a request of their own: an unknown block id cannot fail the update.  The
    // two requests write different files and are sent side by side (2026-11-16: one service round
    // trip less per stage at start-up).
    let mut optional = hashes.clone();
    let required = std::thread::scope(|s| {
        let opt = s.spawn(|| {
            let _ = fetch_blocks(
                dir,
                release,
                &OPTIONAL_META_FILES,
                &mut optional,
                force,
                zid,
                ahead,
            );
        });
        let r = fetch_blocks(dir, release, &META_FILES, &mut hashes, force, zid, ahead);
        let _ = opt.join();
        r
    });
    required?;
    if !metadata_complete(dir) {
        return Err(format!(
            "{release}: service did not return all seven required blocks"
        ));
    }
    for name in OPTIONAL_META_FILES {
        if let Some(h) = optional.get(name) {
            hashes.insert(name.into(), h.clone());
        }
    }
    Ok(Value::Object(hashes))
}

/// The block list of a metadata request: each block of `names` with the hash of the copy in `dir`
/// (zeros without a readable copy, or to `force` a download).
fn block_list(dir: &Path, names: &[&str], hashes: &Map<String, Value>, force: bool) -> Vec<String> {
    use rayon::prelude::*;
    names
        .par_iter()
        .map(|m| {
            let have = hashes.get(*m).and_then(Value::as_str).filter(|_| {
                !force
                    && crate::metadata::read(&dir.join(format!("{m}.meta")))
                        .is_ok_and(|v| v.get(*m).is_some_and(Value::is_object))
            });
            format!(
                "{{\"id\":{},\"hash\":{}}}",
                json!(m),
                json!(have.unwrap_or("00000000000000000000000000000000"))
            )
        })
        .collect()
}

/// One metadata-service request for `names`, as the player `zid`; writes each returned block as
/// `<name>.meta` and records its hash.
fn fetch_blocks(
    dir: &Path,
    release: &str,
    names: &[&str],
    hashes: &mut serde_json::Map<String, Value>,
    force: bool,
    zid: &str,
    ahead: &Ahead,
) -> Result<(), String> {
    let blocks = block_list(dir, names, hashes, force);
    let doc = metadata_request(release, &blocks, zid, ahead)?;
    let mut found = Vec::new();
    collect_blocks(&doc["responseData"]["blocks"], &mut found);
    for block in found {
        let Some(name) = block["id"].as_str().filter(|n| names.contains(n)) else {
            continue;
        };
        let data = &block["data"];
        if data.is_null() || data == "null" {
            continue;
        }
        // a version the service does not serve (2026-12-20: 6.9.81): every block comes back with a
        // non-zero returnCode and an empty list
        if !block_served(block) {
            return Err(format!(
                "{release}/{name}: not served by the metadata service (returnCode {})",
                block["returnCode"]
            ));
        }
        let value: Value = match data {
            Value::String(s) => {
                serde_json::from_str(s).map_err(|e| format!("{release}/{name}: {e}"))?
            }
            v => v.clone(),
        };
        let value = if value.get(name).is_some() {
            value
        } else {
            json!({name: value})
        };
        if !value[name].is_object() {
            return Err(format!("{release}/{name}: expected metadata object"));
        }
        let text = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        write_atomic(&dir.join(format!("{name}.meta")), &text)?;
        let hash = block["hash"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| crate::sha256::sha256_hex(&text));
        hashes.insert(name.into(), json!(hash));
    }
    Ok(())
}

/// Whether the service delivered a block: returnCode 0 (or none) and data that is not an empty
/// list.
fn block_served(block: &Value) -> bool {
    block["returnCode"].as_i64().unwrap_or(0) == 0
        && !block["data"].as_array().is_some_and(Vec::is_empty)
        && block["data"] != ""
}

/// One request to the metadata service for the blocks `blocks` (`{"id":..,"hash":..}` each) of the
/// game version `release`, as the player `zid`; the answer, once its responseCode is success (0)
/// or partial success (610).
fn metadata_request(
    release: &str,
    blocks: &[String],
    zid: &str,
    ahead: &Ahead,
) -> Result<Value, String> {
    let answer = ahead.answer(&metadata_key(release, blocks), || {
        metadata_post(release, blocks, zid)
    })?;
    let doc: Value = serde_json::from_slice(&answer)
        .map_err(|e| format!("{release}: invalid metadata JSON ({e})"))?;
    if !matches!(
        doc.get("responseCode").and_then(Value::as_i64),
        Some(0) | Some(610)
    ) {
        return Err(format!(
            "{release}: metadata service answered {}: {}",
            doc["responseCode"], doc["responseMessage"]
        ));
    }
    Ok(doc)
}

/// The version and the blocks (with the hashes in hand) a metadata request asks for.
fn metadata_key(release: &str, blocks: &[String]) -> String {
    format!("metadata {release} [{}]", blocks.join(","))
}

/// The request for the block that names an active OTA (`explicit_branch`).
fn killswitch_block() -> String {
    r#"{"id":"FeatureKillswitches","hash":"00000000000000000000000000000000"}"#.into()
}

/// The answer of `metadata_request`'s request, unread.
fn metadata_post(release: &str, blocks: &[String], zid: &str) -> Result<Vec<u8>, String> {
    let params: [(&str, String, bool); 14] = [
        ("protocolVersion", "5".into(), false),
        ("zid", zid.into(), false),
        ("productName", "csr2".into(), true),
        ("productVersion", release.into(), true),
        ("productPlatform", "googleplay".into(), false),
        ("clientUtc", now_unix().to_string(), false),
        ("utcOffset", "+0.00".into(), false),
        ("sk", "0".repeat(40), false),
        ("lastUniqueId", String::new(), true),
        ("eosEnv", String::new(), false),
        ("segmentsParams", "{}".into(), false),
        ("blockTypes", format!("[{}]", blocks.join(",")), true),
        ("ducs", r#"{"hash":"","cohort":""}"#.into(), false),
        ("a", "1".into(), false),
    ];
    let body = params
        .iter()
        .map(|(k, v, enc)| format!("{k}={}", if *enc { quote(v) } else { v.clone() }))
        .collect::<Vec<_>>()
        .join("&");
    http_post_form(METADATA_URL, &body, 60)
}

fn parse_release(r: &str) -> Option<[u32; 3]> {
    let mut it = r.split('.').map(|p| p.parse::<u32>().ok());
    let v = [it.next()??, it.next()??, it.next()??];
    it.next().is_none().then_some(v)
}

/// First patch number of the over-the-air database updates (2026-12-20): `X.Y.8N` is OTA_N of
/// the X.Y release (6.9.81 = `6_9_0_Release_OTA_1`, 6.9.82 = OTA_2); the real patch versions are
/// below it.  The metadata service never serves an OTA version: its metadata is the Play release's.
pub(crate) const OTA_PATCH: u32 = 80;

/// The release an OTA branch stands for: `6_9_0_Release_OTA_1` -> 6.9.81.  None for a branch that
/// is not an OTA.
fn ota_release(branch: &str) -> Option<String> {
    let parts: Vec<&str> = branch.split('_').collect();
    let nums: Vec<u32> = parts.iter().map_while(|p| p.parse().ok()).collect();
    let pos = parts.iter().position(|p| p.eq_ignore_ascii_case("OTA"))?;
    let n: u32 = parts.get(pos + 1)?.parse().ok()?;
    (nums.len() >= 2 && n > 0).then(|| format!("{}.{}.{}", nums[0], nums[1], OTA_PATCH + n))
}

/// Whether a version is an OTA release (X.Y.8N), which the metadata service never serves.
fn is_ota(release: &str) -> bool {
    parse_release(release).is_some_and(|[_, _, z]| z > OTA_PATCH)
}

/// The first non-empty string `key` anywhere in a JSON value (the FeatureKillswitches block nests
/// its settings; a nested JSON document in a string counts too).
fn find_text(v: &Value, key: &str) -> Option<String> {
    match v {
        Value::Object(o) => o
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| o.values().find_map(|x| find_text(x, key))),
        Value::Array(a) => a.iter().find_map(|x| find_text(x, key)),
        Value::String(s) if s.trim_start().starts_with(['{', '[']) => {
            serde_json::from_str::<Value>(s)
                .ok()
                .and_then(|x| find_text(&x, key))
        }
        _ => None,
    }
}

/// The order of branches (2026-12-22): X.Y.Z, then the OTA number (`6_9_0_Release_OTA_1` is
/// (6, 9, 0, 1), older than `6_9_2_Release`, (6, 9, 2, 0)).  Asset database numbers do not order
/// releases: 6.9.0's OTA_1 has 36255, the later 6.9.2 release 36254.
pub(crate) fn branch_key(branch: &str) -> Option<(u32, u32, u32, u32)> {
    let parts: Vec<&str> = branch.split('_').collect();
    let nums: Vec<u32> = parts.iter().map_while(|p| p.parse().ok()).collect();
    if nums.len() < 3 {
        return None;
    }
    let ota = parts
        .iter()
        .position(|p| p.eq_ignore_ascii_case("OTA"))
        .and_then(|i| parts.get(i + 1)?.parse().ok())
        .unwrap_or(0);
    Some((nums[0], nums[1], nums[2], ota))
}

/// The version the metadata service serves a branch's data under: X.Y.Z (an OTA's is its base
/// release's, `6_9_0_Release_OTA_1` -> 6.9.0).
fn branch_metadata(branch: &str) -> Option<String> {
    branch_key(branch).map(|(x, y, z, _)| format!("{x}.{y}.{z}"))
}

/// Whether a branch belongs to a release's X.Y line (`6_9_0_Release_OTA_1` and 6.9.2).
fn same_line(branch: &str, release: &str) -> bool {
    let nums: Vec<u32> = branch.split('_').map_while(|p| p.parse().ok()).collect();
    parse_release(release).is_some_and(|[x, y, _]| nums.len() >= 2 && nums[0] == x && nums[1] == y)
}

/// The active OTA of a Play release (2026-12-21): `FeatureKillswitches.ExplicitDataBranchName` in
/// its metadata (e.g. `6_9_0_Release_OTA_1` in 6.9.0's while OTA_1 was live; empty in 6.9.2's),
/// when it names a branch of the same X.Y line; None when no OTA is active.
fn explicit_branch(release: &str, zid: &str, ahead: &Ahead) -> Result<Option<String>, String> {
    let doc = metadata_request(release, &[killswitch_block()], zid, ahead)?;
    let mut found = Vec::new();
    collect_blocks(&doc["responseData"]["blocks"], &mut found);
    let Some(block) = found.iter().find(|b| b["id"] == "FeatureKillswitches") else {
        return Ok(None);
    };
    let data = match &block["data"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or(Value::Null),
        v => v.clone(),
    };
    Ok(find_text(&data, "ExplicitDataBranchName").filter(|b| same_line(b, release)))
}

/// The Google Play version of CSR2, as the repository's "Game versions" workflow publishes it.
/// A local file path (no `scheme://`) is read directly (offline use, tests).
fn play_version(url: &str, ahead: &Ahead) -> Result<String, String> {
    let v = if url.contains("://") {
        ahead.json(url)?
    } else {
        serde_json::from_slice(&fs::read(url).map_err(|e| format!("{url}: {e}"))?)
            .map_err(|e| format!("{url}: {e}"))?
    };
    v["play"]["version"]
        .as_str()
        .filter(|s| parse_release(s).is_some())
        .map(str::to_string)
        .ok_or_else(|| "no play.version".into())
}

/// One game-data stage (2026-12-21): the release it stands for, the version its metadata is
/// requested as, and the asset database its car data comes from.
#[derive(Clone, Debug, PartialEq)]
struct StageSpec {
    release: String,
    metadata: String,
    branch: String,
    database: Option<String>,
}

impl StageSpec {
    fn to_json(&self) -> Value {
        json!({"release": self.release, "metadata": self.metadata, "branch": self.branch,
               "database": self.database})
    }
    fn from_json(v: &Value) -> Option<Self> {
        let t = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(Self {
            release: t("release")?,
            metadata: t("metadata")?,
            branch: t("branch").unwrap_or_default(),
            database: t("database"),
        })
    }
}

/// The stage a version names.  `play`: the Google Play version; `explicit`: its active data
/// branch (FeatureKillswitches.ExplicitDataBranchName), if any; `pointer`: the release pointer's
/// (branch, product version).
///
/// * current: the Play release, or its active OTA (6.9.2 with `6_9_0_Release_OTA_1` -> release
///   6.9.81, metadata 6.9.2: the service never serves an OTA).  Its branch: the OTA's, else the
///   pointer's when the pointer names the Play version, else `X_Y_Z_Release`.
fn current_spec(play: &str, explicit: Option<&str>, pointer: Option<(&str, &str)>) -> StageSpec {
    let (release, branch) = match explicit {
        Some(b) => (
            ota_release(b).unwrap_or_else(|| play.to_string()),
            b.to_string(),
        ),
        None => match pointer {
            Some((b, pv)) if pv == play => (play.to_string(), b.to_string()),
            _ => (
                play.to_string(),
                format!("{}_Release", play.replace('.', "_")),
            ),
        },
    };
    StageSpec {
        release,
        metadata: play.to_string(),
        branch,
        database: None,
    }
}

/// The upcoming stage: the release pointer, when it names another branch whose asset database is
/// newer than the current one (when the two agree, nothing is upcoming).  Its metadata is the
/// version the pointer names, or current's when that is an OTA version.
fn upcoming_spec(
    current: &StageSpec,
    current_db: Option<u64>,
    pointer_branch: &str,
    pointer_version: Option<&str>,
    pointer_db: Option<u64>,
) -> Option<StageSpec> {
    let (Some(cur), Some(db)) = (current_db, pointer_db) else {
        return None;
    };
    if pointer_branch == current.branch || db <= cur {
        return None;
    }
    // only a later release (or a later OTA of the current one) is upcoming: an older branch the
    // pointer still names is a previous release
    if let (Some(p), Some(c)) = (branch_key(pointer_branch), branch_key(&current.branch))
        && p <= c
    {
        return None;
    }
    let release = pointer_version
        .map(str::to_string)
        .or_else(|| ota_release(pointer_branch))
        .unwrap_or_else(|| derive_release(pointer_branch));
    let metadata = if is_ota(&release) {
        current.metadata.clone()
    } else {
        release.clone()
    };
    Some(StageSpec {
        release,
        metadata,
        branch: pointer_branch.to_string(),
        database: Some(db.to_string()),
    })
}

/// The stages a metadata update installs (2026-12-21).  `fallback`: set only when no fallback
/// carries over (a fresh installation, or the first update of a two-stage installation, whose
/// stages are recomputed): the active OTA's base data.
#[derive(Clone, Debug)]
struct StagePlan {
    current: StageSpec,
    fallback: Option<StageSpec>,
    upcoming: Option<StageSpec>,
}

/// The tracked stages of an installed tracker (none for a two-stage or missing tracker).
fn tracked(old: &Value, stage: &str) -> Option<StageSpec> {
    StageSpec::from_json(&old["stages"][stage])
}

/// Whether an installed tracker is of the three-stage layout (else the update recomputes the
/// stages instead of rotating them).
fn three_stage(old: &Value) -> bool {
    old["stages"].is_object()
}

/// The stages after an update: a new current release (another `release` than the tracked one)
/// moves the tracked current to fallback and drops the old fallback; an upcoming version that is
/// replaced or withdrawn never moves.  A two-stage tracker is recomputed: the plan's fallback, else
/// its fallback version when that is not the new current one.
fn next_stages(old: &Value, plan: &StagePlan) -> (Option<StageSpec>, bool) {
    if !three_stage(old) {
        let kept = old["fallback"]
            .as_str()
            .filter(|f| *f != plan.current.metadata && plan.fallback.is_none())
            .map(|f| StageSpec {
                release: f.to_string(),
                metadata: f.to_string(),
                branch: format!("{}_Release", f.replace('.', "_")),
                database: None,
            });
        return (plan.fallback.clone().or(kept), false);
    }
    match tracked(old, "current") {
        Some(c) if c.release != plan.current.release => (Some(c), true),
        _ => (
            tracked(old, "fallback").or_else(|| plan.fallback.clone()),
            false,
        ),
    }
}

/// Stage the metadata of the plan's stages beside the live tree (`assets/metadata-stage`), never
/// touching the live data.  Current and upcoming are refreshed (unchanged blocks are not sent
/// again); a carried-over fallback is downloaded only when incomplete (or forced); a stage that
/// moves keeps its files.  An upcoming version whose metadata cannot be had is left out (logged),
/// it never fails the update.  The injected downloader lets the tests run without the service.
fn prepare_metadata(
    dirs: &DataDirs,
    plan: &StagePlan,
    force: bool,
    download: &mut impl FnMut(&Path, &str, Value, bool) -> Result<Value, String>,
    log: &mut Vec<String>,
) -> Result<StagedMetadata, String> {
    let old = crate::metadata::versions(&dirs.meta)?;
    let (fallback, rotate) = next_stages(&old, plan);
    let old_current = tracked(&old, "current").or_else(|| {
        old["current"].as_str().map(|c| StageSpec {
            release: c.to_string(),
            metadata: c.to_string(),
            branch: String::new(),
            database: None,
        })
    });
    let mut next = old.clone();
    let mut specs: Vec<(&str, StageSpec)> = vec![("current", plan.current.clone())];
    if let Some(f) = fallback {
        specs.push(("fallback", f));
    }
    if let Some(u) = &plan.upcoming {
        specs.push(("upcoming", u.clone()));
    }
    let path = dirs.assets.join("metadata-stage");
    if path.exists() {
        fs::remove_dir_all(&path).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    let result = (|| {
        let mut stages = serde_json::Map::new();
        let mut hashes = serde_json::Map::new();
        for (stage, spec) in &specs {
            // where the stage's files come from: the same stage, or current when it moves to
            // fallback; a stage that is new or now another version starts empty
            let source = match *stage {
                "fallback" if rotate => Some("current"),
                "fallback" if three_stage(&old) => Some("fallback"),
                "fallback" => old["fallback"]
                    .as_str()
                    .filter(|f| *f == spec.metadata && plan.fallback.is_none())
                    .map(|_| "fallback"),
                "current" => old_current
                    .as_ref()
                    .filter(|c| c.metadata == spec.metadata)
                    .map(|_| "current"),
                _ => tracked(&old, stage)
                    .filter(|u| u.metadata == spec.metadata)
                    .map(|_| "upcoming"),
            };
            let dest = path.join(stage);
            fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
            let mut have = json!({});
            if let Some(src) = source {
                let from = if src == "current" {
                    crate::metadata::current_dir(&dirs.meta)
                } else {
                    dirs.meta.join(src)
                };
                for name in all_meta_files() {
                    let file = format!("{name}.meta");
                    if from.join(&file).exists() {
                        fs::copy(from.join(&file), dest.join(&file)).map_err(|e| e.to_string())?;
                    }
                }
                have = old["hashes"][src].clone();
            }
            let carried = *stage == "fallback";
            let fetch = !carried || !metadata_complete(&dest) || (force && !rotate);
            let got = if !fetch {
                Ok(have)
            } else if let Some(same) = specs
                .iter()
                .take_while(|(s, _)| s != stage)
                .find(|(_, o)| o.metadata == spec.metadata)
                .map(|(s, _)| *s)
            {
                // the same metadata version as a stage already staged (an OTA and its base, an
                // upcoming OTA): a copy, not a second download
                copy_metadata_tree(&path.join(same), &dest).map(|_| hashes[same].clone())
            } else {
                download(&dest, &spec.metadata, have, force)
            };
            let got = got.and_then(|h| {
                if metadata_complete(&dest) {
                    Ok(h)
                } else {
                    Err(format!("{stage} {} is incomplete", spec.metadata))
                }
            });
            match got {
                Ok(h) => {
                    hashes.insert(stage.to_string(), h);
                    stages.insert(stage.to_string(), spec.to_json());
                    next[*stage] = json!(spec.metadata);
                }
                Err(e) if *stage == "upcoming" => {
                    log.push(format!(
                        "upcoming {} left out: its metadata is not available ({e})",
                        spec.release
                    ));
                    fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(e),
            }
        }
        for stage in crate::metadata::STAGES {
            if !stages.contains_key(stage)
                && let Some(o) = next.as_object_mut()
            {
                o.remove(stage);
            }
        }
        next["stages"] = Value::Object(stages);
        next["hashes"] = Value::Object(hashes);
        let mut changed = Vec::new();
        for stage in crate::metadata::STAGES {
            for name in all_meta_files() {
                let rel = format!("{stage}/{name}.meta");
                if fs::read(dirs.meta.join(&rel)).ok() != fs::read(path.join(&rel)).ok() {
                    changed.push(rel);
                }
            }
        }
        let tracker = serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?;
        if fs::read(dirs.meta.join(crate::metadata::TRACKER))
            .ok()
            .as_deref()
            != Some(&tracker)
        {
            changed.push(crate::metadata::TRACKER.into());
        }
        fs::write(path.join(crate::metadata::TRACKER), tracker).map_err(|e| e.to_string())?;
        Ok(changed)
    })();
    match result {
        Ok(changed) => Ok(StagedMetadata { path, changed }),
        Err(e) => {
            let _ = fs::remove_dir_all(&path);
            Err(e)
        }
    }
}

/// Download the bundle `name` of an asset catalogue's entries to `path`, unless the version `have`
/// is already there.  The version downloaded, None when up to date.
fn fetch_bundle(
    entries: &[Value],
    name: &str,
    have: Option<&str>,
    path: &Path,
    force: bool,
    progress: &dyn Fn(&str),
) -> Result<Option<String>, String> {
    let entry = entries
        .iter()
        .find(|e| e["code"] == name)
        .or_else(|| {
            entries.iter().find(|e| {
                e["code"]
                    .as_str()
                    .is_some_and(|c| c.eq_ignore_ascii_case(name))
            })
        })
        .ok_or_else(|| format!("{name}: not in the asset catalogue"))?;
    let code = entry["code"].as_str().unwrap_or(name);
    let version = entry["version"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| entry["version"].to_string());
    if !force && have == Some(version.as_str()) && path.exists() {
        progress(&format!("{name} {version}: up to date"));
        return Ok(None);
    }
    progress(&format!("downloading {name} {version}…"));
    let bytes = http_get(
        &ASTC_URL
            .replace("{asset}", code)
            .replace("{version}", &version),
        300,
    )
    .map_err(|e| format!("{name}: {e}"))?;
    if !bytes.starts_with(b"UnityFS") {
        return Err(format!("{name}: download is not a UnityFS bundle"));
    }
    unity::bundle_files(&bytes).map_err(|e| format!("{name}: unreadable bundle ({e})"))?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    write_atomic(path, &bytes)?;
    Ok(Some(version))
}

/// Download changed bundles + metadata and rebuild the derived data.  `progress` receives
/// human-readable steps.  Never leaves partially written data behind.
pub fn update(
    dirs: &DataDirs,
    cfg: &AssetConfig,
    force: bool,
    progress: &dyn Fn(&str),
) -> UpdateReport {
    let mut rep = UpdateReport::default();
    let say = |rep: &mut UpdateReport, s: String| {
        progress(&s);
        rep.log.push(s);
    };
    if let Err(e) = fs::create_dir_all(&dirs.assets) {
        rep.errors.push(format!("{}: {e}", dirs.assets.display()));
        return rep;
    }
    let mut state = read_state(dirs);
    let installed = crate::metadata::versions(&dirs.meta).unwrap_or_else(|_| json!({}));
    let zid = cfg.player_id.clone();
    let ahead = Ahead::for_update(dirs, cfg, &installed, force);
    // ---- which versions the stages are (2026-12-21): current = the Google Play release (or its
    // active OTA), upcoming = the release pointer when it is ahead of current
    let mut log = Vec::new();
    let (pointer_branch, pointer_version, pointer_db) = fetch_branch(cfg, &ahead, &mut log);
    let pointer_ok = pointer_version.is_some() || pointer_db.is_some();
    let tracked_current = tracked(&installed, "current");
    let play_known = match &cfg.release {
        Some(r) => Some(r.clone()),
        None => match play_version(&cfg.versions_url, &ahead) {
            Ok(v) => Some(v),
            Err(e) => {
                log.push(format!(
                    "Google Play version lookup failed ({e}); keeping the installed version"
                ));
                None
            }
        },
    }
    // a lookup outage: the tracked current version (never the pointer's, which names the upcoming
    // version, nor a two-stage tracker's "current", which could be one: 2026-12-20's rc installed
    // 6.9.3 as current)
    .or_else(|| tracked_current.as_ref().map(|c| c.metadata.clone()));
    // without either, an installation keeps its game data as it is; only a first setup (nothing
    // installed) starts from the configured branch's version
    let play = match play_known {
        Some(p) => p,
        None if !dirs.has_runtime_data() => derive_release(&cfg.branch),
        None => {
            for l in log {
                say(&mut rep, l);
            }
            rep.errors.push(
                "game data: the Google Play version is unknown; kept the installed game data"
                    .into(),
            );
            match fetch_records(dirs, &cfg.records_url, &ahead) {
                Ok((n, changed)) => {
                    rep.list_changed |= changed;
                    say(&mut rep, format!("world records: {n} cars"));
                }
                Err(e) => rep
                    .errors
                    .push(format!("world records: {e} (kept the previous list)")),
            }
            return rep;
        }
    };
    // the active OTA; without a Player ID (or when the service fails) the tracked one, if it is
    // still the OTA of this Play release
    let tracked_ota = || {
        tracked_current
            .as_ref()
            .filter(|c| c.metadata == play && ota_release(&c.branch).is_some())
            .map(|c| c.branch.clone())
    };
    let explicit = if zid.is_empty() {
        tracked_ota()
    } else {
        match explicit_branch(&play, &zid, &ahead) {
            Ok(b) => b,
            Err(e) => {
                log.push(format!(
                    "active OTA lookup failed ({e}); keeping the installed one"
                ));
                tracked_ota()
            }
        }
    };
    let mut current = current_spec(
        &play,
        explicit.as_deref(),
        pointer_version
            .as_deref()
            .map(|v| (pointer_branch.as_str(), v)),
    );
    for l in log {
        say(&mut rep, l);
    }
    say(
        &mut rep,
        format!(
            "Google Play {play}: current {} (branch {})",
            current.release, current.branch
        ),
    );
    // the CDN's per-branch pointer first, the release service's "version" as fallback
    let branch_db = |branch: &str| -> Result<String, String> {
        ahead
            .json(&VERSION_URL.replace("{release}", branch))
            .and_then(|v| {
                v.get("version")
                    .map(|x| {
                        x.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| x.to_string())
                    })
                    .ok_or_else(|| "no version in asset database pointer".to_string())
            })
    };
    let db_version = branch_db(&current.branch).or_else(|e| {
        pointer_db
            .clone()
            .filter(|_| pointer_branch == current.branch)
            .ok_or(e)
    });
    let catalogue = db_version.and_then(|db| {
        ahead
            .json(&DATABASE_URL.replace("{db}", &db))
            .map(|v| (db, v))
    });
    let mut current_cat = None;
    match catalogue {
        Err(e) => rep.errors.push(format!("asset catalogue: {e}")),
        Ok((db, cat)) => {
            say(&mut rep, format!("asset database {db}"));
            current.database = Some(db.clone());
            state["branch"] = json!(current.branch);
            state["asset_database"] = json!(db);
            current_cat = Some(cat);
        }
    }
    // upcoming: the pointer's version when it is ahead (a lookup outage keeps the tracked one)
    let upcoming = if !pointer_ok {
        tracked(&installed, "upcoming")
    } else {
        let p_db = pointer_db
            .clone()
            .or_else(|| branch_db(&pointer_branch).ok())
            .and_then(|d| d.parse::<u64>().ok());
        let c_db = current
            .database
            .as_deref()
            .and_then(|d| d.parse::<u64>().ok());
        upcoming_spec(
            &current,
            c_db,
            &pointer_branch,
            pointer_version.as_deref(),
            p_db,
        )
    };
    let upcoming_cat = match &upcoming {
        Some(u) => {
            let db = u.database.clone().unwrap_or_default();
            match ahead.json(&DATABASE_URL.replace("{db}", &db)) {
                Ok(cat) => {
                    say(
                        &mut rep,
                        format!(
                            "upcoming {} (branch {}, asset database {db})",
                            u.release, u.branch
                        ),
                    );
                    Some(cat)
                }
                Err(e) => {
                    rep.errors.push(format!("upcoming asset catalogue: {e}"));
                    None
                }
            }
        }
        None => None,
    };
    // a fallback that nothing carries over (a fresh or a two-stage installation) under an OTA:
    // the OTA's base data (its asset database's base_version), with the Play release's metadata
    let carried_fallback = three_stage(&installed)
        && (tracked(&installed, "fallback").is_some()
            || tracked_current
                .as_ref()
                .is_some_and(|c| c.release != current.release));
    let mut base = None;
    // the release before current, when the pointer still names it (2026-12-22: 6.9.0's OTA_1,
    // current until 6.9.2 went public): its data and its own metadata
    let older = pointer_ok
        && matches!((branch_key(&pointer_branch), branch_key(&current.branch)), (Some(p), Some(c)) if p < c);
    if !carried_fallback && older {
        let db = pointer_db
            .clone()
            .or_else(|| branch_db(&pointer_branch).ok());
        match db.map(|db| {
            ahead
                .json(&DATABASE_URL.replace("{db}", &db))
                .map(|c| (db, c))
        }) {
            Some(Ok((db, cat))) => {
                let spec = StageSpec {
                    release: pointer_version
                        .clone()
                        .or_else(|| ota_release(&pointer_branch))
                        .unwrap_or_else(|| derive_release(&pointer_branch)),
                    metadata: branch_metadata(&pointer_branch).unwrap_or_else(|| play.clone()),
                    branch: pointer_branch.clone(),
                    database: Some(db.clone()),
                };
                say(
                    &mut rep,
                    format!(
                        "fallback: the previous release {} (branch {}, asset database {db})",
                        spec.release, spec.branch
                    ),
                );
                base = Some((spec, cat));
            }
            Some(Err(e)) => say(
                &mut rep,
                format!("the previous release's data is not available ({e})"),
            ),
            None => {}
        }
    }
    if base.is_none() && !carried_fallback && ota_release(&current.branch).is_some() {
        let base_db = current_cat.as_ref().and_then(|c| {
            c.get(0)?
                .get("base_version")
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x.to_string())
                })
                .filter(|s| !s.is_empty() && s != "null")
        });
        match base_db.map(|db| {
            ahead
                .json(&DATABASE_URL.replace("{db}", &db))
                .map(|c| (db, c))
        }) {
            Some(Ok((db, cat))) => {
                let spec = StageSpec {
                    release: catalogue_product_version(&cat)
                        .filter(|r| *r != current.release)
                        .unwrap_or_else(|| play.clone()),
                    metadata: play.clone(),
                    branch: cat[0]["branch_name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    database: Some(db.clone()),
                };
                say(
                    &mut rep,
                    format!(
                        "fallback: the OTA's base {} (asset database {db})",
                        spec.release
                    ),
                );
                base = Some((spec, cat));
            }
            // not served by the CDN (2026-12-21: 35427, HTTP 403): no fallback until the next
            // rotation; nothing the user can act on, so a log line, not a warning
            Some(Err(e)) => say(
                &mut rep,
                format!(
                    "the OTA's base data is not available ({e}): no fallback until the next release"
                ),
            ),
            None => say(
                &mut rep,
                "the OTA names no base database: no fallback yet".into(),
            ),
        }
    }
    // ---- ASTC bundles: current's car and name bundles (the names from the newest stage, so new
    // cars have theirs), upcoming's and the OTA base's car bundle
    let entries = |cat: &Option<Value>| -> Vec<Value> {
        cat.as_ref()
            .and_then(|c| c.get(1))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let cur_entries = entries(&current_cat);
    let up_entries = entries(&upcoming_cat);
    let names_entries = if up_entries.is_empty() {
        &cur_entries
    } else {
        &up_entries
    };
    let bundle = |rep: &mut UpdateReport,
                  state: &mut Value,
                  key: &str,
                  list: &[Value],
                  name: &str,
                  path: PathBuf|
     -> bool {
        if list.is_empty() {
            return false;
        }
        let have = state[key][name].as_str().map(str::to_string);
        match fetch_bundle(list, name, have.as_deref(), &path, force, progress) {
            Ok(Some(v)) => {
                state[key][name] = json!(v);
                if key == "bundles" {
                    rep.bundles_updated.push(format!("{name} {v}"));
                } else {
                    rep.bundles_updated.push(format!("{key}/{name} {v}"));
                }
                true
            }
            Ok(None) => false,
            Err(e) => {
                rep.errors.push(e);
                false
            }
        }
    };
    bundle(
        &mut rep,
        &mut state,
        "bundles",
        &cur_entries,
        CAR_BUNDLE,
        dirs.bundle_path(CAR_BUNDLE),
    );
    bundle(
        &mut rep,
        &mut state,
        "bundles",
        names_entries,
        NAMES_BUNDLE,
        dirs.bundle_path(NAMES_BUNDLE),
    );
    let upcoming_bundle_new = upcoming_cat.is_some()
        && bundle(
            &mut rep,
            &mut state,
            "upcoming_bundles",
            &up_entries,
            CAR_BUNDLE,
            dirs.stage_bundle_path("upcoming", CAR_BUNDLE),
        );
    if let Some((_, cat)) = &base {
        let list = entries(&Some(cat.clone()));
        bundle(
            &mut rep,
            &mut state,
            "fallback_bundles",
            &list,
            CAR_BUNDLE,
            dirs.stage_bundle_path("fallback", CAR_BUNDLE),
        );
    }
    let plan = StagePlan {
        current: current.clone(),
        fallback: base.as_ref().map(|(s, _)| s.clone()),
        upcoming: upcoming
            .clone()
            .filter(|_| upcoming_cat.is_some() || !pointer_ok),
    };
    say(
        &mut rep,
        format!(
            "metadata current {}{}; checking the other stages…",
            plan.current.metadata,
            plan.upcoming
                .as_ref()
                .map(|u| format!(", upcoming {}", u.metadata))
                .unwrap_or_default()
        ),
    );
    let staged_meta = if zid.is_empty() {
        rep.errors.push(format!(
            "metadata: {NO_PLAYER_ID} (kept the installed stages)"
        ));
        None
    } else {
        let mut mlog = Vec::new();
        let r = prepare_metadata(
            dirs,
            &plan,
            force,
            &mut |d: &Path, r: &str, h: Value, f: bool| download_metadata(d, r, h, f, &zid, &ahead),
            &mut mlog,
        );
        for l in mlog {
            say(&mut rep, l);
        }
        match r {
            Ok(mut staged) => {
                let filled = fill_new_cars(&mut staged, &mut |d, r, h| {
                    fetch_blocks(d, r, &[crate::new_cars::BLOCK], h, false, &zid, &ahead)
                });
                if let Err(e) = filled {
                    say(&mut rep, format!("the new-cars list was left out ({e})"));
                }
                Some(staged)
            }
            Err(e) => {
                rep.errors
                    .push(format!("metadata: {e} (kept the installed stages)"));
                None
            }
        }
    };
    let metadata_changed = staged_meta.as_ref().is_some_and(|m| !m.changed.is_empty());
    // ---- install: back up the live data, write, rebuild, validate, roll back on failure
    let names_changed = rep
        .bundles_updated
        .iter()
        .any(|b| b.starts_with(NAMES_BUNDLE))
        || !dirs.names_path().exists();
    let car_bundle_new = rep
        .bundles_updated
        .iter()
        .any(|b| b.starts_with(CAR_BUNDLE))
        || ((force || !dirs.has_car_data()) && dirs.bundle_path(CAR_BUNDLE).exists());
    let extract = |rep: &mut UpdateReport, path: PathBuf, what: &str| {
        say(rep, format!("extracting the {what} car database…"));
        match fs::read(path)
            .map_err(|e| e.to_string())
            .and_then(|b| extract_car_data(&b))
        {
            Ok(cd) => Some(cd),
            Err(e) => {
                rep.errors
                    .push(format!("{what} car database: {e} (kept the previous data)"));
                None
            }
        }
    };
    let car_data = if car_bundle_new {
        extract(&mut rep, dirs.bundle_path(CAR_BUNDLE), "current")
    } else {
        None
    };
    // the car data of the other stages (2026-12-21), with the staged metadata that names them:
    // upcoming is a delta against current, so it is redone whenever either changes; the OTA base
    // becomes the fallback when nothing carries one over
    let staged_versions = staged_meta
        .as_ref()
        .and_then(|m| crate::metadata::versions(&m.path).ok());
    let mut stage_cars: Vec<(&'static str, Option<CarData>)> = Vec::new();
    if let Some(next) = &staged_versions {
        match tracked(next, "upcoming") {
            Some(_) => {
                let path = dirs.stage_bundle_path("upcoming", CAR_BUNDLE);
                if path.exists()
                    && (upcoming_bundle_new
                        || car_data.is_some()
                        || force
                        || crate::car_fallback::stage_index(&dirs.out, "upcoming").is_none()
                        || tracked(&installed, "upcoming") != tracked(next, "upcoming"))
                    && let Some(cd) = extract(&mut rep, path, "upcoming")
                {
                    stage_cars.push(("upcoming", Some(cd)));
                }
            }
            None => {
                if crate::car_fallback::stage_index(&dirs.out, "upcoming").is_some() {
                    stage_cars.push(("upcoming", None));
                }
            }
        }
        // a fallback the stages no longer have (a two-stage fallback of the current version):
        // its car data goes too
        if tracked(next, "fallback").is_none()
            && crate::car_fallback::stage_index(&dirs.out, "fallback").is_some()
        {
            stage_cars.push(("fallback", None));
        }
        if let Some((spec, _)) = &base
            && tracked(next, "fallback").as_ref() == Some(spec)
            && tracked(&installed, "fallback").as_ref() != Some(spec)
        {
            let path = dirs.stage_bundle_path("fallback", CAR_BUNDLE);
            if let Some(cd) = extract(&mut rep, path, "fallback") {
                stage_cars.push(("fallback", Some(cd)));
            }
        }
    }
    if (car_data.is_some() || metadata_changed || !stage_cars.is_empty())
        && install(
            dirs,
            staged_meta.as_ref().filter(|_| metadata_changed),
            car_data.as_ref(),
            &stage_cars,
            &mut rep,
            progress,
        )
        && car_data.is_some()
        && let Some(o) = state["bundles"].as_object_mut()
    {
        // rolled back: the car bundle is installed again at the next start
        o.remove(CAR_BUNDLE);
    }
    if let Some(staged) = staged_meta {
        let _ = fs::remove_dir_all(staged.path);
    }
    if let Ok(versions) = crate::metadata::versions(&dirs.meta) {
        state["game_version"] = tracked(&versions, "current")
            .map(|c| json!(c.release))
            .unwrap_or_else(|| versions["current"].clone());
    }
    // 2026-12-16 (rc9 bug): cars of the car database without game metadata (no CarPricing row in
    // either stage, e.g. new cars whose metadata release is not out or did not download) are
    // installed and flagged as incomplete in the car list instead of being held back.
    rep.cars_incomplete = cars_without_metadata(dirs);
    if !rep.cars_incomplete.is_empty() {
        let n = rep.cars_incomplete.len();
        let shown = rep.cars_incomplete[..n.min(8)].join(", ");
        let more = if n > 8 { ", …" } else { "" };
        say(
            &mut rep,
            format!(
                "{n} car(s) without game metadata yet, shown as data incomplete: {shown}{more}"
            ),
        );
    }
    if let Some(o) = state.as_object_mut() {
        o.remove("metadata_hashes");
    }
    if names_changed {
        rep.list_changed = true;
        match refresh_names(dirs) {
            Ok(n) => say(&mut rep, format!("car names: {n} cars")),
            Err(e) => rep.errors.push(format!("car names: {e}")),
        }
    }
    match fetch_records(dirs, &cfg.records_url, &ahead) {
        Ok((n, changed)) => {
            rep.list_changed |= changed;
            say(&mut rep, format!("world records: {n} cars"));
        }
        Err(e) => rep
            .errors
            .push(format!("world records: {e} (kept the previous list)")),
    }
    state["updated_at"] = json!(now_unix());
    state["last_report"] = json!({"bundles_updated": rep.bundles_updated, "metadata_updated": rep.metadata_updated,
        "cars_added": rep.cars_added.len(), "cars_removed": rep.cars_removed.len(), "cars_retained": rep.cars_retained.len(),
        "cars_changed": rep.cars_changed, "cars_incomplete": rep.cars_incomplete, "errors": rep.errors});
    let _ = write_atomic(
        &dirs.state_path(),
        serde_json::to_string_pretty(&state)
            .unwrap_or_default()
            .as_bytes(),
    );
    rep
}

/// Install staged metadata and/or new car data: back up the live data, write, rebuild the fusion
/// capability, validate, and roll back when cars that loaded before no longer load.  Returns
/// whether nothing new is installed (backup failed or rolled back), so the caller fetches the car
/// bundle again at the next start.  The log ends with the time of each step.
fn install(
    dirs: &DataDirs,
    staged_meta: Option<&StagedMetadata>,
    car_data: Option<&CarData>,
    stage_cars: &[(&'static str, Option<CarData>)],
    rep: &mut UpdateReport,
    progress: &dyn Fn(&str),
) -> bool {
    let say = |rep: &mut UpdateReport, s: String| {
        progress(&s);
        rep.log.push(s);
    };
    let mut steps: Vec<String> = Vec::new();
    let mut timed = |name: &str, t: Instant| {
        steps.push(format!("{name} {:.1} s", t.elapsed().as_secs_f64()));
    };
    say(rep, "checking the current data…".into());
    let t = Instant::now();
    let before = validate(&dirs.out, &dirs.meta).ok();
    timed("check", t);
    let backup = dirs.assets.join("backup");
    let t = Instant::now();
    if let Err(e) = make_backup(dirs, &backup) {
        rep.errors
            .push(format!("backup failed, nothing installed: {e}"));
        return true;
    }
    timed("backup", t);
    let mut install_err = None;
    // a new current release: today's current car data becomes the fallback (a two-stage
    // installation is recomputed instead, `next_stages`)
    let rotating = staged_meta.is_some_and(|m| {
        let live = crate::metadata::versions(&dirs.meta).unwrap_or_default();
        let next = crate::metadata::versions(&m.path).unwrap_or_default();
        three_stage(&live)
            && tracked(&live, "current").map(|c| c.release)
                != tracked(&next, "current").map(|c| c.release)
    });
    if rotating {
        if let Err(e) = crate::car_fallback::rotate(&dirs.out) {
            install_err = Some(e);
        } else {
            say(
                rep,
                "car data: the previous version becomes the fallback".into(),
            );
        }
    }
    if let (Some(staged), None) = (staged_meta, &install_err) {
        let t = Instant::now();
        if let Err(e) = install_metadata(&staged.path, &dirs.meta, &backup) {
            install_err = Some(e);
        } else {
            rep.metadata_updated = staged.changed.clone();
        }
        timed("metadata", t);
    }
    if let (Some(cd), None) = (car_data, &install_err) {
        let t = Instant::now();
        if let Err(e) = install_car_data(dirs, cd, rep, Some(&backup)) {
            install_err = Some(e);
        }
        timed("cars", t);
    }
    // the other stages' car data, against the current data now installed
    for (stage, cd) in stage_cars {
        if install_err.is_some() {
            break;
        }
        let t = Instant::now();
        let r = match cd {
            Some(cd) => crate::car_fallback::install_stage(
                &dirs.out, stage, &cd.cars, &cd.curves, &cd.index,
            )
            .map(|n| {
                format!(
                    "car data: {stage} {} cars, {n} differing from current",
                    cd.cars.len()
                )
            }),
            None => crate::car_fallback::remove_stage(&dirs.out, stage)
                .map(|_| format!("car data: {stage} removed")),
        };
        match r {
            Ok(msg) => say(rep, msg),
            Err(e) => install_err = Some(e),
        }
        timed(stage, t);
    }
    if install_err.is_none() {
        // fusion capability for every car of every stage
        let t = Instant::now();
        let index = crate::car_fallback::effective_index(&dirs.out, crate::metadata::DataMode::ALL)
            .ok()
            .map(Value::Object);
        match index
            .ok_or_else(|| "index.json unreadable".to_string())
            .and_then(|i| fusion_capability(&dirs.meta, &i))
        {
            Ok(fc) => {
                if let Err(e) = write_atomic(
                    &dirs.out.join("car_fusion_capability.json"),
                    serde_json::to_string_pretty(&fc)
                        .unwrap_or_default()
                        .as_bytes(),
                ) {
                    install_err = Some(e);
                }
            }
            Err(e) => install_err = Some(format!("fusion capability: {e}")),
        }
        timed("fusion capability", t);
    }
    say(rep, "validating the new data…".into());
    let t = Instant::now();
    let after = match install_err {
        None => validate(&dirs.out, &dirs.meta),
        Some(e) => Err(e),
    };
    timed("validate", t);
    let regressed = match (&before, &after) {
        (_, Err(e)) => Some(e.clone()),
        (Some((_, bad_before)), Ok((_, bad_after))) => {
            let newly: Vec<&String> = bad_after
                .iter()
                .filter(|c| !bad_before.contains(c))
                .collect();
            (!newly.is_empty())
                .then(|| format!("{} cars no longer load (e.g. {})", newly.len(), newly[0]))
        }
        (None, Ok(_)) => None,
    };
    let rolled_back = match regressed {
        Some(why) => {
            let t = Instant::now();
            let r = restore_backup(dirs, &backup);
            timed("rollback", t);
            rep.errors.push(format!(
                "update rolled back: {why}{}",
                r.err()
                    .map(|e| format!(" (restore: {e})"))
                    .unwrap_or_default()
            ));
            rep.metadata_updated.clear();
            rep.cars_added.clear();
            rep.cars_removed.clear();
            rep.cars_changed = 0;
            true
        }
        None => {
            if let Ok((ok, bad)) = &after {
                say(
                    rep,
                    format!("data OK: {ok} cars load ({} unloadable)", bad.len()),
                );
            }
            rep.data_changed = true;
            false
        }
    };
    rep.log.push(format!("install steps: {}", steps.join(", ")));
    rolled_back
}

const BACKUP_OUT: [&str; 3] = ["curves.json", "index.json", "car_fusion_capability.json"];

fn copy_dir_files(from: &Path, to: &Path) -> Result<(), String> {
    fs::create_dir_all(to).map_err(|e| e.to_string())?;
    if !from.exists() {
        return Ok(());
    }
    for e in fs::read_dir(from).map_err(|e| e.to_string())? {
        let e = e.map_err(|e| e.to_string())?;
        if e.file_type().map_err(|e| e.to_string())?.is_file() {
            fs::copy(e.path(), to.join(e.file_name())).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Rollback data of one install in `assets/backup` (2026-11-16: only what the install changes;
/// the whole car folder and both metadata stages used to be copied, most of a slow start-up after
/// a game-data update):
/// * `out/<derived file>` and `out_fallback/`: copies (a few files);
/// * `out/cars.list`: the car files before the install, and `out/cars/`: the original of each car
///   file the install replaces or deletes ([`save_car_original`], from `install_car_data`);
/// * `meta/`: the live metadata tree, moved aside when the install replaces it
///   ([`install_metadata`]); `meta.none` when there was none.
fn make_backup(dirs: &DataDirs, b: &Path) -> Result<(), String> {
    let _ = fs::remove_dir_all(b);
    fs::create_dir_all(b.join("out").join("cars")).map_err(|e| e.to_string())?;
    let cars: Vec<String> = match fs::read_dir(dirs.out.join("cars")) {
        Ok(d) => d
            .filter_map(|e| {
                let e = e.ok()?;
                e.file_type()
                    .ok()?
                    .is_file()
                    .then(|| e.file_name().into_string().ok())?
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    write_atomic(
        &b.join("out").join("cars.list"),
        &serde_json::to_vec(&cars).map_err(|e| e.to_string())?,
    )?;
    for f in BACKUP_OUT {
        if dirs.out.join(f).exists() {
            fs::copy(dirs.out.join(f), b.join("out").join(f)).map_err(|e| e.to_string())?;
        }
    }
    for stage in ["fallback", "upcoming"] {
        copy_metadata_tree(
            &crate::car_fallback::stage_dir(&dirs.out, stage),
            &b.join(format!("out_{stage}")),
        )?;
    }
    Ok(())
}

/// Before the install replaces or deletes the car file `file`: its original into the backup
/// (once).
fn save_car_original(b: &Path, file: &Path) -> Result<(), String> {
    let Some(name) = file.file_name() else {
        return Ok(());
    };
    let dst = b.join("out").join("cars").join(name);
    if file.is_file() && !dst.exists() {
        fs::copy(file, &dst).map_err(|e| format!("backup of {}: {e}", file.display()))?;
    }
    Ok(())
}

/// Replace the live metadata tree by the staged one; the live tree is moved into the backup
/// first (a rename; a copy where the file system refuses it).  On an error the live tree is
/// either still in place or completely in the backup.
fn install_metadata(staged: &Path, meta: &Path, b: &Path) -> Result<(), String> {
    let saved = b.join("meta");
    let _ = fs::remove_dir_all(&saved);
    if meta.exists() {
        if fs::rename(meta, &saved).is_err() {
            if let Err(e) = copy_metadata_tree(meta, &saved) {
                let _ = fs::remove_dir_all(&saved);
                return Err(format!("metadata backup: {e}"));
            }
            fs::remove_dir_all(meta).map_err(|e| e.to_string())?;
        }
    } else {
        fs::write(b.join("meta.none"), b"").map_err(|e| e.to_string())?;
    }
    replace_metadata(staged, meta)
}

fn restore_backup(dirs: &DataDirs, b: &Path) -> Result<(), String> {
    let cars = dirs.out.join("cars");
    fs::create_dir_all(&cars).map_err(|e| e.to_string())?;
    let keep: BTreeSet<std::ffi::OsString> = serde_json::from_slice::<Vec<String>>(
        &fs::read(b.join("out").join("cars.list")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?
    .into_iter()
    .map(Into::into)
    .collect();
    for e in fs::read_dir(&cars).map_err(|e| e.to_string())?.flatten() {
        if !keep.contains(&e.file_name()) {
            let _ = fs::remove_file(e.path());
        }
    }
    copy_dir_files(&b.join("out").join("cars"), &cars)?;
    for f in BACKUP_OUT {
        if b.join("out").join(f).exists() {
            fs::copy(b.join("out").join(f), dirs.out.join(f)).map_err(|e| e.to_string())?;
        } else if dirs.out.join(f).exists() {
            fs::remove_file(dirs.out.join(f)).map_err(|e| e.to_string())?;
        }
    }
    if b.join("meta").is_dir() {
        replace_metadata(&b.join("meta"), &dirs.meta)?;
    } else if b.join("meta.none").exists() && dirs.meta.exists() {
        fs::remove_dir_all(&dirs.meta).map_err(|e| e.to_string())?;
    }
    for stage in ["fallback", "upcoming"] {
        let d = crate::car_fallback::stage_dir(&dirs.out, stage);
        replace_metadata(&b.join(format!("out_{stage}")), &d)?;
        if fs::read_dir(&d)
            .map(|mut e| e.next().is_none())
            .unwrap_or(true)
        {
            let _ = fs::remove_dir_all(&d);
        }
    }
    Ok(())
}

/// Load every car in index.json through the engine's repository (stock build).  Returns the
/// number of cars that load and the list of cars that do not.
pub fn validate(out: &Path, meta: &Path) -> Result<(usize, Vec<String>), String> {
    let repo = crate::car_repository::CarDataRepository::new(out, meta)?;
    repo.progression_data()?;
    let index = Value::Object(crate::car_fallback::effective_index(
        out,
        crate::metadata::data_mode(meta),
    )?);
    // the cars are independent: loaded side by side (2026-11-16), reported in index order
    use rayon::prelude::*;
    let keys: Vec<&String> = index
        .as_object()
        .ok_or("index.json is not an object")?
        .keys()
        .collect();
    let loads: Vec<bool> = keys
        .par_iter()
        .map(|crdb| {
            repo.load_car(crdb)
                .and_then(|c| {
                    repo.car_domain_info(crdb)?;
                    let _ = c.build_native(
                        Some([-1; crate::fusion::CATEGORY_COUNT]),
                        None,
                        false,
                        true,
                        None,
                    );
                    Ok(())
                })
                .is_ok()
        })
        .collect();
    let ok = loads.iter().filter(|l| **l).count();
    let bad: Vec<String> = keys
        .iter()
        .zip(&loads)
        .filter(|(_, l)| !**l)
        .map(|(k, _)| (*k).clone())
        .collect();
    if ok < 100 {
        return Err(format!("only {ok} cars load"));
    }
    // one complete optimizer context as an end-to-end check
    let probe = ["Mini_CooperS_2014", "Pininfarina_Battista_2020"]
        .into_iter()
        .find(|c| index.get(*c).is_some());
    if let Some(c) = probe {
        repo.optimizer_context(c, None, None, false, true, None, true, None, None)?;
    }
    Ok((ok, bad))
}

fn collect_blocks<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
    match node {
        Value::Object(o) if o.contains_key("data") => out.push(node),
        Value::Object(o) => o.values().for_each(|v| collect_blocks(v, out)),
        Value::Array(a) => a.iter().for_each(|v| collect_blocks(v, out)),
        _ => {}
    }
}

/// Write the extracted cars into `out/` (per-file atomic replace) and report the differences.
/// `backup`: the install's rollback data, which receives the original of every car file replaced
/// or deleted here (`save_car_original`).
fn install_car_data(
    dirs: &DataDirs,
    cd: &CarData,
    rep: &mut UpdateReport,
    backup: Option<&Path>,
) -> Result<(), String> {
    let cars_dir = dirs.out.join("cars");
    fs::create_dir_all(&cars_dir).map_err(|e| e.to_string())?;
    // the fallback version's data of every car this install changes or removes (2026-10-14)
    let saved = crate::car_fallback::preserve(&dirs.out, &cd.cars, &cd.curves)?;
    let fallback = crate::car_fallback::fallback_index(&dirs.out).unwrap_or_default();
    let old: BTreeSet<String> = fs::read_dir(&cars_dir)
        .map_err(|e| e.to_string())?
        .filter_map(|e| {
            e.ok()?
                .file_name()
                .to_str()?
                .strip_suffix(".json")
                .map(str::to_string)
        })
        .collect();
    // Each car is compared and, when it changed, written; side by side (2026-11-16).  A file
    // with the same bytes is unchanged without parsing it (the installer writes this format).
    use rayon::prelude::*;
    let cars: Vec<(&String, &Value)> = cd.cars.iter().collect();
    let changed: Vec<bool> = cars
        .par_iter()
        .map(|(key, rec)| {
            let path = cars_dir.join(format!("{key}.json"));
            let new_text = serde_json::to_string_pretty(rec).map_err(|e| e.to_string())?;
            let changed = match fs::read(&path) {
                Ok(b) if b == new_text.as_bytes() => false,
                Ok(b) => serde_json::from_slice::<Value>(&b).map_or(true, |v| &v != *rec),
                Err(_) => true,
            };
            if changed {
                if let Some(b) = backup {
                    save_car_original(b, &path)?;
                }
                write_atomic(&path, new_text.as_bytes())?;
            }
            Ok(changed)
        })
        .collect::<Result<_, String>>()?;
    for ((key, _), changed) in cars.iter().zip(changed) {
        if !old.contains(*key) {
            rep.cars_added.push((*key).clone());
        } else if changed {
            rep.cars_changed += 1;
        }
    }
    // the current car data is the bundle alone; a car it dropped stays only as fallback data
    // (when the fallback version has it) and is deleted otherwise
    for key in &old {
        if cd.cars.contains_key(key) {
            continue;
        }
        let path = cars_dir.join(format!("{key}.json"));
        if let Some(b) = backup {
            save_car_original(b, &path)?;
        }
        let _ = fs::remove_file(path);
        if fallback.contains_key(key) {
            rep.cars_retained.push(key.clone());
        } else {
            rep.cars_removed.push(key.clone());
        }
    }
    let same_json = |p: &Path, v: &Value| {
        fs::read_to_string(p)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .is_some_and(|o| &o == v)
    };
    let curves_path = dirs.out.join("curves.json");
    if !same_json(&curves_path, &cd.curves) {
        write_atomic(
            &curves_path,
            serde_json::to_string(&cd.curves)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
    }
    let index_path = dirs.out.join("index.json");
    if !same_json(&index_path, &cd.index) {
        write_atomic(
            &index_path,
            serde_json::to_string_pretty(&cd.index)
                .map_err(|e| e.to_string())?
                .as_bytes(),
        )?;
    }
    rep.log.push(format!(
        "car database: {} cars ({} new, {} changed, {} removed, {} now fallback only; fallback data saved for {saved})",
        cd.cars.len(),
        rep.cars_added.len(),
        rep.cars_changed,
        rep.cars_removed.len(),
        rep.cars_retained.len()
    ));
    Ok(())
}

/// Download the community world-record list into `assets/world_records.json` (only a JSON list
/// with at least one "DB Name" row replaces the previous one).  Returns its row count.
/// Download the world records; how many cars they name, and whether the list is a new one.
fn fetch_records(dirs: &DataDirs, url: &str, ahead: &Ahead) -> Result<(usize, bool), String> {
    if url.is_empty() {
        return Err("no records_url configured".into());
    }
    let bytes = ahead.get(url, 60)?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("invalid JSON ({e})"))?;
    let n = v
        .as_array()
        .map_or(0, |a| a.iter().filter(|r| r["DB Name"].is_string()).count());
    if n == 0 {
        return Err("not a list of records".into());
    }
    let changed = fs::read(dirs.records_path()).ok().as_deref() != Some(&bytes[..]);
    if changed {
        write_atomic(&dirs.records_path(), &bytes)?;
    }
    Ok((n, changed))
}

/// Rebuild `assets/car_names.json` from the local Localisation bundle.
pub fn refresh_names(dirs: &DataDirs) -> Result<usize, String> {
    let alt = dirs.assets.join("Localization_EN.ASTC");
    let path = if dirs.bundle_path(NAMES_BUNDLE).exists() {
        dirs.bundle_path(NAMES_BUNDLE)
    } else {
        alt
    };
    let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let names = car_names_from_bundle(&bytes)?;
    write_atomic(
        &dirs.names_path(),
        serde_json::to_string(&names_json(&names))
            .unwrap_or_default()
            .as_bytes(),
    )?;
    Ok(names.len())
}

/// Current asset state (versions, last update) for the API.
pub fn status(dirs: &DataDirs) -> Value {
    let mut s = read_state(dirs);
    if let Some(o) = s.as_object_mut() {
        o.remove("metadata_hashes");
        o.insert("names_available".into(), json!(dirs.names_path().exists()));
        match crate::metadata::versions(&dirs.meta) {
            Ok(v) => {
                // per stage (2026-12-21): the release it stands for (6.9.81 for an OTA), the
                // metadata version, and whether its data is installed
                let mut stages = serde_json::Map::new();
                for stage in crate::metadata::STAGES {
                    let spec = tracked(&v, stage);
                    let dir = if stage == "current" {
                        crate::metadata::current_dir(&dirs.meta)
                    } else {
                        dirs.meta.join(stage)
                    };
                    stages.insert(
                        stage.into(),
                        json!({
                            "release": spec.as_ref().map(|s| s.release.clone()).or_else(|| v[stage].as_str().map(str::to_string)),
                            "metadata": v[stage],
                            "branch": spec.as_ref().map(|s| s.branch.clone()),
                            "available": metadata_complete(&dir),
                        }),
                    );
                }
                o.insert("metadata_versions".into(), json!({
                "current": v["current"], "fallback": v["fallback"], "upcoming": v["upcoming"],
                "data_mode": crate::metadata::data_mode(&dirs.meta).name(),
                "stages": stages,
                "current_available": metadata_complete(&crate::metadata::current_dir(&dirs.meta)),
                "fallback_available": metadata_complete(&dirs.meta.join("fallback")),
                "upcoming_available": metadata_complete(&dirs.meta.join("upcoming"))
            }));
            }
            Err(e) => {
                o.insert("metadata_error".into(), json!(e));
            }
        }
    }
    s
}

#[cfg(test)]
mod metadata_stage_tests {
    use super::*;

    /// rc9 bug (2026-12-16): a refresh installed the new car database while the metadata stayed on
    /// the installed release (lookup outage or metadata failure), so new cars had no stars until
    /// a second refresh.  The metadata release now comes from the asset database the bundles come
    /// from; cars that still lack metadata are reported (and flagged in the car list).
    #[test]
    fn player_id_as_typed_or_pasted() {
        for (typed, want) in [
            ("12345678901", "12345678901"),
            (" 1234 5678 901 ", "12345678901"),
            ("ZID: 12345678901", "12345678901"),
            ("zid=12345678901", "12345678901"),
            ("Player ID #12345678901", "12345678901"),
            ("", ""),
            ("   ", ""),
        ] {
            assert_eq!(normalize_player_id(typed).as_deref(), Ok(want), "{typed:?}");
        }
        for bad in ["1234", "123456789012345678901", "12345abc", "ZID 12-34-56"] {
            assert!(normalize_player_id(bad).is_err(), "{bad:?}");
        }
        // a stored ID survives the settings file; an invalid one counts as not set
        let cfg = AssetConfig::from_json(Some(&json!({"player_id": "ZID 12345678901"})));
        assert_eq!(cfg.player_id, "12345678901");
        assert_eq!(cfg.to_json()["player_id"], "12345678901");
        assert_eq!(
            AssetConfig::from_json(Some(&json!({"player_id": "abc"}))).player_id,
            ""
        );
        assert_eq!(AssetConfig::default().player_id, "");
    }

    #[test]
    fn metadata_follows_the_asset_database_of_the_same_update() {
        let cat = json!([
            {"version": "36186", "product_version": "6.9.2", "branch_name": "6_9_2_Release"},
            [{"code": "CarMetadata", "version": "1734"}]
        ]);
        assert_eq!(catalogue_product_version(&cat).as_deref(), Some("6.9.2"));
        assert_eq!(catalogue_product_version(&json!([{}, []])), None);
        assert_eq!(
            catalogue_product_version(&json!([{"product_version": ""}])),
            None
        );
        assert_eq!(catalogue_product_version(&json!({})), None);
        // cars without a priced CarPricing row are reported as incomplete, sorted
        let priced: HashSet<String> = ["A_2020".to_string()].into_iter().collect();
        assert_eq!(
            missing_metadata(["C_2027", "A_2020", "B_2026"].into_iter(), &priced),
            ["B_2026", "C_2027"]
        );
    }
    struct Fixture {
        root: PathBuf,
        dirs: DataDirs,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "motioncsr-metadata-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let dirs = DataDirs {
                out: root.join("out"),
                meta: root.join("metadata"),
                assets: root.join("assets"),
            };
            fs::create_dir_all(dirs.out.join("cars")).unwrap();
            fs::create_dir_all(&dirs.assets).unwrap();
            Self { root, dirs }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    fn blocks(dir: &Path, marker: &str) {
        fs::create_dir_all(dir).unwrap();
        for name in META_FILES {
            fs::write(
                dir.join(format!("{name}.meta")),
                json!({name: {"marker":marker}}).to_string(),
            )
            .unwrap();
        }
    }
    fn marker(dir: &Path) -> Value {
        crate::metadata::read(&dir.join("PhysicsMetadata.meta")).unwrap()["PhysicsMetadata"]["marker"].clone()
    }

    fn spec(release: &str, metadata: &str, branch: &str, db: &str) -> StageSpec {
        StageSpec {
            release: release.into(),
            metadata: metadata.into(),
            branch: branch.into(),
            database: Some(db.into()),
        }
    }
    fn plan(
        current: StageSpec,
        fallback: Option<StageSpec>,
        upcoming: Option<StageSpec>,
    ) -> StagePlan {
        StagePlan {
            current,
            fallback,
            upcoming,
        }
    }
    /// The download stub: every block, marked with the version asked for.
    fn stage(
        d: &DataDirs,
        p: &StagePlan,
        fetched: &mut Vec<String>,
    ) -> Result<StagedMetadata, String> {
        prepare_metadata(
            d,
            p,
            false,
            &mut |path: &Path, version: &str, _: Value, _: bool| {
                fetched.push(version.to_string());
                blocks(path, version);
                Ok(json!({"hash": version}))
            },
            &mut Vec::new(),
        )
    }
    fn release_of(meta: &Path, stage: &str) -> Option<String> {
        tracked(&crate::metadata::versions(meta).unwrap(), stage).map(|s| s.release)
    }

    /// 2026-12-21: which versions the stages are.
    #[test]
    fn stage_versions_from_play_ota_and_pointer() {
        assert_eq!(
            ota_release("6_9_0_Release_OTA_1").as_deref(),
            Some("6.9.81")
        );
        assert_eq!(
            ota_release("6_9_0_Release_OTA_2").as_deref(),
            Some("6.9.82")
        );
        assert_eq!(ota_release("6_9_2_Release"), None);
        assert!(is_ota("6.9.81") && !is_ota("6.9.3") && !is_ota("6.9.80"));
        // branches order by version, then OTA, not by database number
        assert!(branch_key("6_9_0_Release_OTA_1") < branch_key("6_9_2_Release"));
        assert!(branch_key("6_9_2_Release") < branch_key("6_9_2_Release_OTA_1"));
        assert!(branch_key("6_9_3_Release") < branch_key("6_10_0_Release"));
        assert_eq!(
            branch_metadata("6_9_0_Release_OTA_1").as_deref(),
            Some("6.9.0")
        );
        assert!(same_line("6_9_0_Release_OTA_1", "6.9.2"));
        assert!(!same_line("6_8_0_Release_OTA_2", "6.9.2"));
        assert!(!same_line("6_9_0_Release_OTA_1", "6.10.0"));
        // the OTA setting, nested in its block, or in a JSON string
        let ks = json!({"FeatureKillswitches": {"x": 1, "Data": {"ExplicitDataBranchName": "6_9_0_Release_OTA_1"}}});
        assert_eq!(
            find_text(&ks, "ExplicitDataBranchName").as_deref(),
            Some("6_9_0_Release_OTA_1")
        );
        let s = json!({"a": "{\"ExplicitDataBranchName\": \" b \"}"});
        assert_eq!(
            find_text(&s, "ExplicitDataBranchName").as_deref(),
            Some("b")
        );
        assert_eq!(
            find_text(
                &json!({"ExplicitDataBranchName": ""}),
                "ExplicitDataBranchName"
            ),
            None
        );
        // Play 6.9.2 with OTA_1 active: release 6.9.81 from the OTA branch, metadata as 6.9.2
        let c = current_spec(
            "6.9.2",
            Some("6_9_0_Release_OTA_1"),
            Some(("6_9_3_Release", "6.9.3")),
        );
        assert_eq!(
            (c.release.as_str(), c.metadata.as_str(), c.branch.as_str()),
            ("6.9.81", "6.9.2", "6_9_0_Release_OTA_1")
        );
        // no OTA: the Play release; the pointer's branch when it names the Play version
        let c2 = current_spec("6.9.2", None, Some(("6_9_2_Release", "6.9.2")));
        assert_eq!(
            (c2.release.as_str(), c2.branch.as_str()),
            ("6.9.2", "6_9_2_Release")
        );
        let c3 = current_spec("6.9.2", None, Some(("6_9_3_Release", "6.9.3")));
        assert_eq!(c3.branch, "6_9_2_Release");
        // 2026-12-22: Play 6.9.2 (36254), the pointer still on 6.9.0's OTA_1 (36255, a higher
        // number): an older release, not upcoming
        let c692 = current_spec("6.9.2", None, Some(("6_9_0_Release_OTA_1", "6.9.81")));
        assert!(
            upcoming_spec(
                &c692,
                Some(36254),
                "6_9_0_Release_OTA_1",
                Some("6.9.81"),
                Some(36255)
            )
            .is_none()
        );
        // upcoming: the pointer when its database is newer than current's
        let up =
            upcoming_spec(&c, Some(36255), "6_9_3_Release", Some("6.9.3"), Some(36300)).unwrap();
        assert_eq!(
            (up.release.as_str(), up.metadata.as_str()),
            ("6.9.3", "6.9.3")
        );
        // the pointer agrees with current, or is not newer: nothing upcoming
        assert!(
            upcoming_spec(
                &c,
                Some(36255),
                "6_9_0_Release_OTA_1",
                Some("6.9.81"),
                Some(36255)
            )
            .is_none()
        );
        assert!(
            upcoming_spec(&c, Some(36255), "6_9_3_Release", Some("6.9.3"), Some(36000)).is_none()
        );
        assert!(upcoming_spec(&c, None, "6_9_3_Release", Some("6.9.3"), Some(36300)).is_none());
        // an upcoming OTA asks the metadata service for current's version
        let up_ota = upcoming_spec(
            &c,
            Some(36255),
            "6_9_0_Release_OTA_2",
            Some("6.9.82"),
            Some(36400),
        )
        .unwrap();
        assert_eq!(
            (up_ota.release.as_str(), up_ota.metadata.as_str()),
            ("6.9.82", "6.9.2")
        );
    }

    /// The lifecycle the stages follow (2026-12-21): an upcoming version that is replaced never
    /// moves; one that goes public becomes current, current becomes fallback, the old fallback
    /// goes.
    #[test]
    fn upcoming_replaced_in_place_public_release_rotates() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        let ota = spec("6.9.81", "6.9.2", "6_9_0_Release_OTA_1", "36255");
        let base = spec("6.9.0", "6.9.2", "6_9_0_Release", "35427");
        let up3 = spec("6.9.3", "6.9.3", "6_9_3_Release", "36300");
        // fresh: the OTA, its base as fallback (the same metadata: one download), 6.9.3 upcoming
        let mut fetched = Vec::new();
        let p = plan(ota.clone(), Some(base.clone()), Some(up3.clone()));
        let staged = stage(d, &p, &mut fetched).unwrap();
        assert_eq!(fetched, ["6.9.2", "6.9.3"]);
        replace_metadata(&staged.path, &d.meta).unwrap();
        let v = crate::metadata::versions(&d.meta).unwrap();
        assert_eq!(
            (
                v["current"].as_str(),
                v["fallback"].as_str(),
                v["upcoming"].as_str()
            ),
            (Some("6.9.2"), Some("6.9.2"), Some("6.9.3"))
        );
        assert_eq!(release_of(&d.meta, "current").as_deref(), Some("6.9.81"));
        assert_eq!(release_of(&d.meta, "fallback").as_deref(), Some("6.9.0"));
        assert_eq!(marker(&d.meta.join("upcoming")), "6.9.3");
        // the same stages again: current and upcoming refreshed, the fallback kept
        let fb = fs::read(d.meta.join("fallback/PhysicsMetadata.meta")).unwrap();
        fetched.clear();
        let staged = stage(d, &plan(ota.clone(), None, Some(up3.clone())), &mut fetched).unwrap();
        assert_eq!(fetched, ["6.9.2", "6.9.3"]);
        assert_eq!(
            fs::read(staged.path.join("fallback/PhysicsMetadata.meta")).unwrap(),
            fb
        );
        replace_metadata(&staged.path, &d.meta).unwrap();
        // Zynga prepares 6.10.0 instead: it replaces 6.9.3 in the upcoming slot, nothing moves
        let up10 = spec("6.10.0", "6.10.0", "6_10_0_Release", "36500");
        fetched.clear();
        let staged = stage(
            d,
            &plan(ota.clone(), None, Some(up10.clone())),
            &mut fetched,
        )
        .unwrap();
        assert_eq!(fetched, ["6.9.2", "6.10.0"]);
        replace_metadata(&staged.path, &d.meta).unwrap();
        assert_eq!(release_of(&d.meta, "current").as_deref(), Some("6.9.81"));
        assert_eq!(release_of(&d.meta, "fallback").as_deref(), Some("6.9.0"));
        assert_eq!(release_of(&d.meta, "upcoming").as_deref(), Some("6.10.0"));
        assert_eq!(marker(&d.meta.join("upcoming")), "6.10.0");
        let cur = fs::read(d.meta.join("current/PhysicsMetadata.meta")).unwrap();
        // 6.10.0 goes public: current, current moves to fallback (with its files), 6.9.0 goes
        let now = spec("6.10.0", "6.10.0", "6_10_0_Release", "36500");
        fetched.clear();
        let staged = stage(d, &plan(now.clone(), None, None), &mut fetched).unwrap();
        assert_eq!(fetched, ["6.10.0"]);
        assert_eq!(
            fs::read(staged.path.join("fallback/PhysicsMetadata.meta")).unwrap(),
            cur
        );
        assert!(!staged.path.join("upcoming").exists());
        replace_metadata(&staged.path, &d.meta).unwrap();
        let v = crate::metadata::versions(&d.meta).unwrap();
        assert_eq!(release_of(&d.meta, "current").as_deref(), Some("6.10.0"));
        assert_eq!(release_of(&d.meta, "fallback").as_deref(), Some("6.9.81"));
        assert_eq!(v["fallback"], "6.9.2");
        assert!(v.get("upcoming").is_none() && release_of(&d.meta, "upcoming").is_none());
        // a new OTA of the current release is a new current release too
        let ota1 = spec("6.10.81", "6.10.0", "6_10_0_Release_OTA_1", "36600");
        fetched.clear();
        let staged = stage(d, &plan(ota1, None, None), &mut fetched).unwrap();
        assert_eq!(fetched, ["6.10.0"]);
        replace_metadata(&staged.path, &d.meta).unwrap();
        assert_eq!(release_of(&d.meta, "fallback").as_deref(), Some("6.10.0"));
    }

    /// A two-stage installation (rc builds before 2026-12-21) is recomputed, never rotated: the
    /// 6.9.3 it installed as "current" must not become the fallback.
    #[test]
    fn two_stage_tracker_is_recomputed() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        blocks(&d.meta.join("current"), "6.9.3");
        blocks(&d.meta.join("fallback"), "6.9.2");
        fs::write(
            d.meta.join(crate::metadata::TRACKER),
            json!({"current":"6.9.3","fallback":"6.9.2","hashes":{},"data_mode":"current"})
                .to_string(),
        )
        .unwrap();
        let ota = spec("6.9.81", "6.9.2", "6_9_0_Release_OTA_1", "36255");
        let base = spec("6.9.0", "6.9.2", "6_9_0_Release", "35427");
        let up3 = spec("6.9.3", "6.9.3", "6_9_3_Release", "36300");
        let mut fetched = Vec::new();
        let staged = stage(d, &plan(ota, Some(base), Some(up3)), &mut fetched).unwrap();
        assert_eq!(fetched, ["6.9.2", "6.9.3"]);
        replace_metadata(&staged.path, &d.meta).unwrap();
        assert_eq!(release_of(&d.meta, "fallback").as_deref(), Some("6.9.0"));
        assert_eq!(marker(&d.meta.join("current")), "6.9.2");
        // the selection survives
        assert_eq!(crate::metadata::data_mode(&d.meta).name(), "current");
        // without an OTA, the two-stage fallback stays when it is another version
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        blocks(&d.meta.join("current"), "6.9.1");
        blocks(&d.meta.join("fallback"), "6.8.0");
        fs::write(
            d.meta.join(crate::metadata::TRACKER),
            json!({"current":"6.9.1","fallback":"6.8.0","hashes":{}}).to_string(),
        )
        .unwrap();
        let mut fetched = Vec::new();
        let staged = stage(
            d,
            &plan(spec("6.9.2", "6.9.2", "6_9_2_Release", "36186"), None, None),
            &mut fetched,
        )
        .unwrap();
        assert_eq!(fetched, ["6.9.2"]);
        assert_eq!(marker(&staged.path.join("fallback")), "6.8.0");
        let v = crate::metadata::versions(&staged.path).unwrap();
        assert_eq!(tracked(&v, "fallback").unwrap().release, "6.8.0");
    }

    #[test]
    fn upcoming_without_metadata_is_left_out_current_failure_fails() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        let cur = spec("6.9.2", "6.9.2", "6_9_2_Release", "36186");
        let up = spec("6.9.3", "6.9.3", "6_9_3_Release", "36300");
        let mut log = Vec::new();
        let staged = prepare_metadata(
            d,
            &plan(cur.clone(), None, Some(up.clone())),
            false,
            &mut |path: &Path, version: &str, _: Value, _: bool| {
                if version == "6.9.3" {
                    return Err("not served".into());
                }
                blocks(path, version);
                Ok(json!({}))
            },
            &mut log,
        )
        .unwrap();
        assert!(!staged.path.join("upcoming").exists());
        assert!(
            crate::metadata::versions(&staged.path)
                .unwrap()
                .get("upcoming")
                .is_none()
        );
        assert!(log[0].contains("upcoming 6.9.3 left out"), "{log:?}");
        assert!(
            prepare_metadata(
                d,
                &plan(cur, None, Some(up)),
                false,
                &mut |_: &Path, _: &str, _: Value, _: bool| Err("offline".into()),
                &mut Vec::new(),
            )
            .is_err()
        );
        assert!(!d.assets.join("metadata-stage").exists());
    }

    #[test]
    fn optional_blocks_survive_a_refresh_that_does_not_return_them() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        let cur = spec("6.9.1", "6.9.1", "6_9_1_Release", "35439");
        let staged = stage(d, &plan(cur.clone(), None, None), &mut Vec::new()).unwrap();
        replace_metadata(&staged.path, &d.meta).unwrap();
        let hm = json!({"HypermodConfig": {"tpMultiplier": 100}}).to_string();
        fs::write(d.meta.join("current/HypermodConfig.meta"), &hm).unwrap();
        // a same-version refresh whose service answer has only the required blocks
        let staged = stage(d, &plan(cur, None, None), &mut Vec::new()).unwrap();
        let got = fs::read_to_string(staged.path.join("current/HypermodConfig.meta")).unwrap();
        assert_eq!(got, hm);
        assert!(OPTIONAL_META_FILES.iter().all(|n| !META_FILES.contains(n)));
    }

    /// 2026-12-23: a carried fallback without the new-cars list gets it, once; one its version does
    /// not have is not asked for again, one that failed is.
    #[test]
    fn carried_fallback_gets_the_new_cars_list() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        let p = plan(
            spec("6.9.2", "6.9.2", "6_9_2_Release", "36254"),
            Some(spec("6.9.81", "6.9.0", "6_9_0_Release_OTA_1", "36255")),
            None,
        );
        let file = format!("{}.meta", crate::new_cars::BLOCK);
        let run = |answer: Result<bool, &str>| {
            let mut staged = stage(d, &p, &mut Vec::new()).unwrap();
            // current's list always comes with its download
            fs::write(staged.path.join("current").join(&file), "{}").unwrap();
            let mut asked = Vec::new();
            fill_new_cars(
                &mut staged,
                &mut |dir: &Path, version: &str, h: &mut Map<String, Value>| {
                    asked.push(version.to_string());
                    if answer? {
                        fs::write(dir.join(&file), "{}").unwrap();
                        h.insert(crate::new_cars::BLOCK.into(), json!("h1"));
                    }
                    Ok(())
                },
            )
            .unwrap();
            assert!(metadata_complete(&staged.path.join("fallback")));
            replace_metadata(&staged.path, &d.meta).unwrap();
            asked
        };
        assert_eq!(run(Err("timeout")), ["6.9.0"]);
        assert_eq!(run(Ok(true)), ["6.9.0"]);
        assert!(d.meta.join("fallback").join(&file).exists());
        assert!(run(Ok(true)).is_empty());
        fs::remove_file(d.meta.join("fallback").join(&file)).unwrap();
        assert_eq!(run(Err("6.9.0/x: not served by the service")), ["6.9.0"]);
        assert!(run(Ok(true)).is_empty());
    }

    /// 2026-12-24: an answer fetched ahead serves exactly its own request, once.
    #[test]
    fn answers_fetched_ahead_serve_only_their_own_request() {
        let ahead = Ahead::default();
        let blocks = |hash: &str| vec![format!("{{\"id\":\"CarPricing\",\"hash\":\"{hash}\"}}")];
        ahead.send(
            metadata_key("6.9.2", &blocks("a")),
            || Ok(b"early".to_vec()),
        );
        ahead.send("https://x/failed".into(), || Err("no network".into()));
        let ask = |key: &str| ahead.answer(key, || Ok(b"asked".to_vec()));
        for other in [
            metadata_key("6.9.3", &blocks("a")),
            metadata_key("6.9.2", &blocks("b")),
            metadata_key("6.9.2", &[]),
        ] {
            assert_eq!(ask(&other).unwrap(), b"asked");
        }
        let key = metadata_key("6.9.2", &blocks("a"));
        assert_eq!(ask(&key).unwrap(), b"early");
        assert_eq!(ask(&key).unwrap(), b"asked");
        // a failure is the request's own answer: it is not asked twice
        assert_eq!(ask("https://x/failed").unwrap_err(), "no network");
    }

    #[test]
    fn data_mode_selects_stages_but_not_what_is_deleted() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        let staged = stage(
            d,
            &plan(
                spec("6.9.81", "6.9.2", "6_9_0_Release_OTA_1", "36255"),
                Some(spec("6.9.0", "6.9.2", "6_9_0_Release", "35427")),
                Some(spec("6.9.3", "6.9.3", "6_9_3_Release", "36300")),
            ),
            &mut Vec::new(),
        )
        .unwrap();
        replace_metadata(&staged.path, &d.meta).unwrap();
        let pricing = |stage: &str, ids: &[&str]| {
            let rows: Vec<Value> = ids.iter().map(|i| json!({"id": i})).collect();
            fs::write(
                d.meta.join(stage).join("CarPricing.meta"),
                json!({"CarPricing": {"pricingList": rows}}).to_string(),
            )
            .unwrap();
        };
        pricing("upcoming", &["a", "new"]);
        pricing("current", &["a"]);
        pricing("fallback", &["a", "old"]);
        let ids = |m: &str| {
            crate::metadata::set_data_mode(&d.meta, crate::metadata::DataMode::parse(m).unwrap())
                .unwrap();
            crate::metadata::load(&d.meta, "CarPricing").unwrap()["CarPricing"]["pricingList"]
                .as_array()
                .unwrap()
                .len()
        };
        assert_eq!(ids("current+fallback"), 2);
        assert_eq!(ids("current"), 1);
        assert_eq!(ids("fallback"), 2);
        assert_eq!(ids("upcoming"), 2);
        assert_eq!(ids("upcoming+current+fallback"), 3);
        ids("upcoming+current");
        // the tracker keeps the selection through a metadata refresh
        let staged = stage(
            d,
            &plan(
                spec("6.9.81", "6.9.2", "6_9_0_Release_OTA_1", "36255"),
                None,
                None,
            ),
            &mut Vec::new(),
        )
        .unwrap();
        assert_eq!(
            crate::metadata::data_mode(&staged.path).name(),
            "upcoming+current"
        );
    }

    #[test]
    fn first_install_can_back_up_and_roll_back_an_empty_data_folder() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        fs::remove_dir_all(&d.out).unwrap();
        assert!(!d.has_runtime_data());
        let backup = d.assets.join("backup");
        make_backup(d, &backup).unwrap();
        // A failed first install must remove its derived files, so the next launch retries.
        fs::create_dir_all(d.out.join("cars")).unwrap();
        fs::write(d.out.join("cars/new.json"), "{}").unwrap();
        for name in BACKUP_OUT {
            fs::write(d.out.join(name), "{}").unwrap();
        }
        fs::create_dir_all(d.out.join("upcoming")).unwrap();
        fs::write(d.out.join("upcoming/index.json"), "{}").unwrap();
        let stage_dir = d.assets.join("stage-first");
        blocks(&stage_dir.join("current"), "new");
        assert!(!d.meta.exists());
        install_metadata(&stage_dir, &d.meta, &backup).unwrap();
        assert!(d.has_runtime_data());
        restore_backup(d, &backup).unwrap();
        assert!(!d.has_runtime_data());
        assert!(!d.meta.exists());
        assert!(!d.out.join("cars/new.json").exists());
        assert!(!d.out.join("upcoming").exists());
        for name in BACKUP_OUT {
            assert!(!d.out.join(name).exists());
        }
        // Every stage can be generated without an installed snapshot.
        let mut fetched = Vec::new();
        let staged = stage(
            d,
            &plan(
                spec("6.9.1", "6.9.1", "6_9_1_Release", "35439"),
                Some(spec("6.8.0", "6.8.0", "6_8_0_Release", "35000")),
                None,
            ),
            &mut fetched,
        )
        .unwrap();
        assert_eq!(fetched, ["6.9.1", "6.8.0"]);
        assert!(metadata_complete(&staged.path.join("current")));
        assert!(metadata_complete(&staged.path.join("fallback")));
        make_backup(d, &backup).unwrap();
        // Rollback also works if installation failed before creating any car files.
        fs::remove_dir_all(&d.out).unwrap();
        restore_backup(d, &backup).unwrap();
        assert!(!d.has_runtime_data());
    }

    #[test]
    fn failed_or_incomplete_download_does_not_advance_versions() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        blocks(&d.meta, "original");
        let p = plan(spec("6.10.0", "6.10.0", "6_10_0_Release", "1"), None, None);
        assert!(
            prepare_metadata(
                d,
                &p,
                false,
                &mut |_: &Path, _: &str, _: Value, _: bool| Err("offline".into()),
                &mut Vec::new()
            )
            .is_err()
        );
        assert!(
            prepare_metadata(
                d,
                &p,
                false,
                &mut |path: &Path, _: &str, _: Value, _: bool| {
                    fs::write(
                        path.join("PhysicsMetadata.meta"),
                        r#"{"PhysicsMetadata":{}}"#,
                    )
                    .unwrap();
                    Ok(json!({}))
                },
                &mut Vec::new()
            )
            .is_err()
        );
        assert_eq!(marker(&d.meta), "original");
        assert!(!d.meta.join(crate::metadata::TRACKER).exists());
        assert!(!d.assets.join("metadata-stage").exists());
    }

    #[test]
    fn rollback_restores_both_stages_tracker_and_derived_data() {
        let fixture = Fixture::new();
        let d = &fixture.dirs;
        blocks(&d.meta.join("current"), "6.9.1");
        blocks(&d.meta.join("fallback"), "6.8.0");
        fs::write(
            d.meta.join(crate::metadata::TRACKER),
            json!({"current":"6.9.1","fallback":"6.8.0"}).to_string(),
        )
        .unwrap();
        for name in BACKUP_OUT {
            fs::write(d.out.join(name), "original").unwrap();
        }
        let backup = d.assets.join("backup");
        make_backup(d, &backup).unwrap();
        // the install puts a broken tree in place (no fallback stage, broken tracker)
        let stage = d.assets.join("stage-broken");
        blocks(&stage.join("current"), "broken");
        fs::write(stage.join(crate::metadata::TRACKER), "broken").unwrap();
        install_metadata(&stage, &d.meta, &backup).unwrap();
        assert_eq!(marker(&d.meta.join("current")), "broken");
        assert!(!d.meta.join("fallback").exists());
        fs::write(d.out.join("car_fusion_capability.json"), "broken").unwrap();
        restore_backup(d, &backup).unwrap();
        assert_eq!(marker(&d.meta.join("current")), "6.9.1");
        assert_eq!(marker(&d.meta.join("fallback")), "6.8.0");
        assert_eq!(
            crate::metadata::versions(&d.meta).unwrap()["current"],
            "6.9.1"
        );
        assert_eq!(
            fs::read_to_string(d.out.join("car_fusion_capability.json")).unwrap(),
            "original"
        );
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    /// The backup keeps the list of car files and the originals of only the cars the install
    /// replaces or deletes; a rollback restores exactly the previous car folder (2026-11-16).
    #[test]
    fn rollback_restores_changed_removed_and_added_cars() {
        let root = std::env::temp_dir().join(format!("csr2-backup-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dirs = DataDirs {
            out: root.join("out"),
            meta: root.join("metadata"),
            assets: root.join("assets"),
        };
        let cars = dirs.out.join("cars");
        fs::create_dir_all(&cars).unwrap();
        fs::create_dir_all(&dirs.meta).unwrap();
        let car = |v: i64| json!({"Key": "x", "v": v});
        let text = |v: i64| serde_json::to_string_pretty(&car(v)).unwrap();
        for (k, v) in [("Same_1", 1), ("Changed_2", 2), ("Gone_3", 3)] {
            fs::write(cars.join(format!("{k}.json")), text(v)).unwrap();
        }
        fs::write(dirs.out.join("index.json"), "{}").unwrap();
        fs::write(dirs.out.join("curves.json"), "{}").unwrap();
        let backup = dirs.assets.join("backup");
        make_backup(&dirs, &backup).unwrap();
        let cd = CarData {
            cars: [
                ("Same_1".to_string(), car(1)),
                ("Changed_2".to_string(), car(20)),
                ("New_4".to_string(), car(4)),
            ]
            .into_iter()
            .collect(),
            curves: json!({}),
            index: json!({"Same_1": {}, "Changed_2": {}, "New_4": {}}),
        };
        let mut rep = UpdateReport::default();
        install_car_data(&dirs, &cd, &mut rep, Some(&backup)).unwrap();
        assert_eq!(rep.cars_added, ["New_4"]);
        assert_eq!(rep.cars_changed, 1);
        assert!(!cars.join("Gone_3.json").exists());
        // only the replaced and the deleted car were copied
        let mut saved: Vec<_> = fs::read_dir(backup.join("out/cars"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        saved.sort();
        assert_eq!(saved, ["Changed_2.json", "Gone_3.json"]);
        restore_backup(&dirs, &backup).unwrap();
        let mut now: Vec<_> = fs::read_dir(&cars)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        now.sort();
        assert_eq!(now, ["Changed_2.json", "Gone_3.json", "Same_1.json"]);
        for (k, v) in [("Same_1", 1), ("Changed_2", 2), ("Gone_3", 3)] {
            assert_eq!(
                fs::read_to_string(cars.join(format!("{k}.json"))).unwrap(),
                text(v)
            );
        }
        assert_eq!(
            fs::read_to_string(dirs.out.join("index.json")).unwrap(),
            "{}"
        );
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod retention_tests {
    use super::*;

    /// A car the new bundle drops moves to the fallback car data when the fallback version has it,
    /// with its curves; a car neither version has is deleted.
    #[test]
    fn dropped_cars_move_to_the_fallback_or_go() {
        let root = std::env::temp_dir().join(format!("csr2-retain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dirs = DataDirs {
            out: root.join("out"),
            meta: root.join("metadata"),
            assets: root.join("assets"),
        };
        fs::create_dir_all(dirs.out.join("cars")).unwrap();
        fs::create_dir_all(&dirs.meta).unwrap();
        let car =
            |curve: &str| json!({"Key": "x", "Engine": {"AssignedFromDataTorqueCurve_id": curve}});
        for (k, c) in [("A_1", "11"), ("Kept_2", "22"), ("Gone_3", "33")] {
            fs::write(
                dirs.out.join("cars").join(format!("{k}.json")),
                car(c).to_string(),
            )
            .unwrap();
        }
        fs::write(
            dirs.out.join("index.json"),
            json!({"A_1": {"pp": 1}, "Kept_2": {"pp": 2}, "Gone_3": {"pp": 3}}).to_string(),
        )
        .unwrap();
        fs::write(
            dirs.out.join("curves.json"),
            json!({"11": [1], "22": [2], "33": [3]}).to_string(),
        )
        .unwrap();
        // the fallback version has A_1 and Kept_2
        fs::create_dir_all(crate::car_fallback::dir(&dirs.out)).unwrap();
        fs::write(
            crate::car_fallback::dir(&dirs.out).join("index.json"),
            json!({"A_1": {"pp": 1}, "Kept_2": {"pp": 2}}).to_string(),
        )
        .unwrap();
        let cd = CarData {
            cars: [("A_1".to_string(), car("11"))].into_iter().collect(),
            curves: json!({"11": [1]}),
            index: json!({"A_1": {"pp": 1}}),
        };
        let mut rep = UpdateReport::default();
        install_car_data(&dirs, &cd, &mut rep, None).unwrap();
        assert_eq!(rep.cars_retained, vec!["Kept_2".to_string()]);
        assert_eq!(rep.cars_removed, vec!["Gone_3".to_string()]);
        let read =
            |p: PathBuf| serde_json::from_str::<Value>(&fs::read_to_string(p).unwrap()).unwrap();
        // the current data is the bundle alone
        assert_eq!(read(dirs.out.join("index.json")), cd.index);
        assert_eq!(read(dirs.out.join("curves.json")), cd.curves);
        assert!(!dirs.out.join("cars/Kept_2.json").exists());
        assert!(!dirs.out.join("cars/Gone_3.json").exists());
        // Kept_2 lives on as fallback data, with its curve under a fallback id
        let fb = crate::car_fallback::dir(&dirs.out);
        assert_eq!(
            read(fb.join("cars/Kept_2.json"))["Engine"]["AssignedFromDataTorqueCurve_id"],
            "fb:22"
        );
        assert_eq!(read(fb.join("curves.json"))["fb:22"], json!([2]));
        let both = crate::car_fallback::effective_index(&dirs.out, crate::metadata::DataMode::ALL)
            .unwrap();
        assert!(both.contains_key("Kept_2") && !both.contains_key("Gone_3"));
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod install_bench {
    use super::*;

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            if e.file_type().unwrap().is_dir() {
                copy_tree(&e.path(), &to.join(e.file_name()));
            } else {
                fs::copy(e.path(), to.join(e.file_name())).unwrap();
            }
        }
    }

    /// A whole update against the real services, on a copy of a data folder, with and without the
    /// requests sent ahead: the time of each and that both leave the same files.
    /// `CSR2_BENCH_DATA=<data folder> CSR2_BENCH_CONFIG=<file with the assets settings> cargo test
    /// --release update_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn update_live() {
        let src = PathBuf::from(std::env::var("CSR2_BENCH_DATA").expect("CSR2_BENCH_DATA"));
        let cfg = fs::read(std::env::var("CSR2_BENCH_CONFIG").expect("CSR2_BENCH_CONFIG")).unwrap();
        let cfg = AssetConfig::from_json(Some(&serde_json::from_slice(&cfg).unwrap()));
        let root = std::env::temp_dir().join(format!("csr2-update-bench-{}", std::process::id()));
        fn files(dir: &Path, rel: &str, out: &mut BTreeMap<String, String>) {
            for e in fs::read_dir(dir).unwrap() {
                let e = e.unwrap();
                let name = format!("{rel}{}", e.file_name().to_string_lossy());
                if e.path().is_dir() {
                    files(&e.path(), &format!("{name}/"), out);
                } else if name != "assets/asset_state.json" {
                    let hash = crate::sha256::sha256_hex(&fs::read(e.path()).unwrap());
                    out.insert(name, hash);
                }
            }
        }
        let mut trees = Vec::new();
        for (label, ahead, folder) in [("one after the other", "0", "a"), ("sent ahead", "1", "b")]
        {
            // the only test that sets it, and ignored tests run on their own
            unsafe { std::env::set_var("CSR2_UPDATE_AHEAD", ahead) };
            let _ = fs::remove_dir_all(root.join(folder));
            copy_tree(&src, &root.join(folder));
            let dirs = DataDirs {
                out: root.join(folder).join("out"),
                meta: root.join(folder).join("metadata"),
                assets: root.join(folder).join("assets"),
            };
            for run in 1..=5 {
                let t = Instant::now();
                let rep = update(&dirs, &cfg, false, &|line| {
                    if run == 5 {
                        println!("    {:5} ms  {line}", t.elapsed().as_millis());
                    }
                });
                println!(
                    "{label}, run {run}: {} ms; data changed {}, list changed {}, errors {}",
                    t.elapsed().as_millis(),
                    rep.data_changed,
                    rep.list_changed,
                    rep.errors.len()
                );
            }
            let mut tree = BTreeMap::new();
            files(&root.join(folder), "", &mut tree);
            trees.push(tree);
        }
        let _ = fs::remove_dir_all(&root);
        println!("{} files compared", trees[0].len());
        assert!(trees[0] == trees[1], "the two ways left different files");
    }

    /// The metadata check of a start-up (no download: the service answers "unchanged").
    #[test]
    #[ignore]
    fn prepare_timing() {
        let src = PathBuf::from(std::env::var("CSR2_BENCH_DATA").expect("CSR2_BENCH_DATA"));
        let root = std::env::temp_dir().join(format!("csr2-prepare-bench-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        copy_tree(&src.join("metadata"), &root.join("metadata"));
        let dirs = DataDirs {
            out: root.join("out"),
            meta: root.join("metadata"),
            assets: root.join("assets"),
        };
        fs::create_dir_all(&dirs.assets).unwrap();
        let release = crate::metadata::versions(&dirs.meta).unwrap()["current"]
            .as_str()
            .unwrap()
            .to_string();
        let p = StagePlan {
            current: StageSpec {
                release: release.clone(),
                metadata: release.clone(),
                branch: String::new(),
                database: None,
            },
            fallback: None,
            upcoming: None,
        };
        let t = Instant::now();
        let staged = prepare_metadata(
            &dirs,
            &p,
            false,
            &mut |dir: &Path, _v: &str, hashes: Value, _f: bool| {
                // what download_metadata reads before its request: every block it has
                let t = Instant::now();
                for m in META_FILES {
                    let _ = crate::metadata::read(&dir.join(format!("{m}.meta")));
                }
                println!("  pre-request parse {:.2} s", t.elapsed().as_secs_f64());
                Ok(hashes)
            },
            &mut Vec::new(),
        )
        .unwrap();
        println!(
            "PREPARE {:.2} s, changed {:?}",
            t.elapsed().as_secs_f64(),
            staged.changed
        );
        let t = Instant::now();
        let ok = metadata_complete(&staged.path.join("current"));
        println!(
            "  one metadata_complete {:.2} s {ok}",
            t.elapsed().as_secs_f64()
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// Start-up install of a game-data update on a copy of real data (CSR2_BENCH_DATA = a folder
    /// with out/ and metadata/): changed metadata and 25 changed cars.  `cargo test --release
    /// install_timing -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn install_timing() {
        let src = PathBuf::from(std::env::var("CSR2_BENCH_DATA").expect("CSR2_BENCH_DATA"));
        let root = std::env::var("CSR2_BENCH_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("csr2-install-bench-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        copy_tree(&src.join("out"), &root.join("out"));
        copy_tree(&src.join("metadata"), &root.join("metadata"));
        let dirs = DataDirs {
            out: root.join("out"),
            meta: root.join("metadata"),
            assets: root.join("assets"),
        };
        fs::create_dir_all(&dirs.assets).unwrap();
        // staged metadata: the live tree with one changed block
        let stage = dirs.assets.join("metadata-stage");
        copy_tree(&dirs.meta, &stage);
        let f = crate::metadata::current_dir(&stage).join("PhysicsMetadata.meta");
        let mut v: Value = serde_json::from_slice(&fs::read(&f).unwrap()).unwrap();
        v["PhysicsMetadata"]["_bench"] = json!(1);
        fs::write(&f, serde_json::to_vec(&v).unwrap()).unwrap();
        let staged = StagedMetadata {
            path: stage,
            changed: vec!["current/PhysicsMetadata.meta".into()],
        };
        // car data: the installed cars, 25 of them changed
        let mut cars = BTreeMap::new();
        for e in fs::read_dir(dirs.out.join("cars")).unwrap() {
            let p = e.unwrap().path();
            let k = p.file_stem().unwrap().to_str().unwrap().to_string();
            cars.insert(
                k,
                serde_json::from_slice::<Value>(&fs::read(&p).unwrap()).unwrap(),
            );
        }
        for (i, v) in cars.values_mut().enumerate() {
            if i % 52 == 0 {
                v["_bench"] = json!(i);
            }
        }
        let read = |n: &str| {
            serde_json::from_slice::<Value>(&fs::read(dirs.out.join(n)).unwrap()).unwrap()
        };
        let cd = CarData {
            cars,
            curves: read("curves.json"),
            index: read("index.json"),
        };
        let mut rep = UpdateReport::default();
        let t = Instant::now();
        let rolled_back = install(&dirs, Some(&staged), Some(&cd), &[], &mut rep, &|_| {});
        println!(
            "INSTALL {:.2} s rolled_back={rolled_back} changed={} errors={:?}",
            t.elapsed().as_secs_f64(),
            rep.cars_changed,
            rep.errors
        );
        for l in rep.log.iter().rev().take(3) {
            println!("  {l}");
        }
        let _ = fs::remove_dir_all(&root);
    }
}

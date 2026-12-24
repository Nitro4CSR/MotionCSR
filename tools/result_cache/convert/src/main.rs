//! One-time conversion of a result cache in the first format (`cache/native-v1/<kind>/<key>.json`,
//! one JSON file per entry) to the pack file of this engine (`results-v2-<engine>.pack`).
//!
//! usage: convert-result-cache OLD_CACHE_DIR NEW_CACHE_DIR [--upload RELAY_URL]
//!
//! `--upload` also sends the converted build searches to the online cache relay (`relay/`) as the
//! administrator (token in CSR2_ONLINE_TOKEN), so they are served at once: the developer's own
//! results, of the current simulation code.
//!
//! Only entries computed by an engine whose simulation code is this one are converted.  The engine
//! fingerprint of the first format covered every source file and the package version; the builds
//! below are the ones since the last simulation change (2026-12-08).  Each was reconstructed from
//! the backups and reproduces its fingerprint exactly, and they differ from this tool's simulation
//! code only in files outside the new fingerprint (launcher, downloader, web UI car information).
//! The tool refuses to run when its own engine fingerprint is not the one that list was checked
//! against, so it cannot attach old results to different simulation code.

use std::path::Path;

use csr2_core::result_cache::{ResultCache, engine_fingerprint, key_of};
use serde_json::{Value, json};

/// The engine fingerprint (format 2) of the simulation code the list below was checked against.
const TARGET_ENGINE: &str = "a0740c1227aaa15322ccef805dfe26843c9a7072098e8e9ca2b57cf8f538cf47";

/// First-format engine fingerprints with this simulation code (2026-12-08 .. 2026-12-18).
const SAME_SIMULATION: &[&str] = &[
    "0b86fcf9f670e21bf970b6c75f6810bf3adeda7b92a99450a3f36623ebcdf4c9",
    "7a3ca875f99be8f8af0f85ed3299eba81fc03c8a9476b0efc3cb5aa1c7df7150",
    "a8d039833a030ec66cbee3d47ffc7d62f77ade0a756ea68a1f5ab5124fc3179f",
    "d3ced39cd0a16d82fb7bd1f111d2dc8702234e81e6532f49ff9e42eae38898d0",
    "f140402065edea2bf9067ea7454c7ef25478b66454e8a390494579cd786e18c7",
];

/// The fields a key of either format has (`result_cache::key_payload`).
const KEY_FIELDS: &[&str] = &[
    "schema", "kind", "engine", "data", "car", "request", "shift_margin", "launch_mode",
    "input_grid", "track_condition",
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (from, to, upload) = match args.as_slice() {
        [from, to] => (from, to, None),
        [from, to, flag, url] if flag == "--upload" => match std::env::var("CSR2_ONLINE_TOKEN") {
            Ok(token) if !token.trim().is_empty() => (from, to, Some((url.trim_end_matches('/').to_string(), token))),
            _ => {
                eprintln!("--upload needs the administrator token in CSR2_ONLINE_TOKEN");
                std::process::exit(2);
            }
        },
        _ => {
            eprintln!("usage: convert-result-cache OLD_CACHE_DIR NEW_CACHE_DIR [--upload RELAY_URL]");
            std::process::exit(2);
        }
    };
    if engine_fingerprint() != TARGET_ENGINE {
        eprintln!(
            "this tool was checked for the engine {TARGET_ENGINE}, but is built with {}: \
             the simulation code changed, so the old entries cannot be converted",
            engine_fingerprint()
        );
        std::process::exit(1);
    }
    let mut files = Vec::new();
    for kind in ["cold", "fixed", "search"] {
        if let Ok(rd) = std::fs::read_dir(Path::new(from).join("native-v1").join(kind)) {
            files.extend(rd.flatten().map(|e| e.path()));
        }
    }
    files.sort();
    let cache = ResultCache::new(to);
    let (mut converted, mut other_engine, mut unreadable) = (0, 0, 0);
    let (mut uploaded, mut upload_failed) = (0, 0);
    for path in &files {
        match convert(path) {
            Ok(Some((payload, value))) => {
                cache.put(&payload, &value);
                // read back through the store, exactly as the optimizer will
                if ResultCache::new(to).get(&payload).as_ref() != Some(&value) {
                    eprintln!("{}: the stored entry does not read back", path.display());
                    std::process::exit(1);
                }
                converted += 1;
                if let Some((url, token)) = &upload
                    && payload["kind"] == json!("search")
                {
                    match send(url, token, &payload, &value) {
                        Ok(()) => uploaded += 1,
                        Err(e) => {
                            eprintln!("{}: upload: {e}", path.display());
                            upload_failed += 1;
                        }
                    }
                }
            }
            Ok(None) => other_engine += 1,
            Err(e) => {
                eprintln!("{}: {e}", path.display());
                unreadable += 1;
            }
        }
    }
    let size = cache
        .pack_path()
        .and_then(|p| std::fs::metadata(p).ok())
        .map_or(0, |m| m.len());
    println!(
        "{} entries: {converted} converted, {other_engine} from other simulation code (dropped), \
         {unreadable} unreadable; {} ({size} bytes)",
        files.len(),
        cache.pack_path().map(|p| p.display().to_string()).unwrap_or_default()
    );
    if upload.is_some() {
        println!("uploaded {uploaded} build searches, {upload_failed} failed");
    }
}

/// One administrator upload (`POST /v1/results`); the token goes in curl's config on stdin.
fn send(url: &str, token: &str, payload: &Value, value: &Value) -> Result<(), String> {
    use std::io::Write;
    let engine = engine_fingerprint();
    let body = json!({"engine": engine, "key": key_of(payload), "kind": "search", "payload": payload, "value": value});
    let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
    let config = format!(
        "url = {}\nrequest = \"POST\"\nheader = {}\nheader = \"Content-Type: application/json\"\ndata-binary = {}\nsilent\nshow-error\nmax-time = 30\nwrite-out = \"%{{http_code}}\"\noutput = {}\n",
        q(&format!("{url}/v1/results")),
        q(&format!("Authorization: Bearer {token}")),
        q(&body.to_string()),
        q(if cfg!(windows) { "NUL" } else { "/dev/null" })
    );
    let mut child = std::process::Command::new("curl")
        .args(["--config", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    child.stdin.take().unwrap().write_all(config.as_bytes()).map_err(|e| e.to_string())?;
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    match String::from_utf8_lossy(&out.stdout).trim() {
        "200" | "201" => Ok(()),
        code => Err(format!("HTTP {code} {}", String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// The new key payload and the value of one old entry; None for an entry of another engine.
fn convert(path: &Path) -> Result<Option<(Value, Value)>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let entry: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let (Some(key), Some(value)) = (entry.get("key"), entry.get("value")) else {
        return Err("not a cache entry".into());
    };
    // the file name is the hash of the embedded key
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    if key_of(key) != stem {
        return Err("the file name is not the hash of its key".into());
    }
    let obj = key.as_object().ok_or("the key is not an object")?;
    if obj.get("schema") != Some(&json!(1)) || obj.keys().any(|k| !KEY_FIELDS.contains(&k.as_str()))
    {
        return Err("not a first-format key".into());
    }
    let engine = obj.get("engine").and_then(Value::as_str).unwrap_or("");
    if !SAME_SIMULATION.contains(&engine) {
        return Ok(None);
    }
    let mut payload = key.clone();
    payload["schema"] = json!(csr2_core::result_cache::CACHE_SCHEMA);
    payload["engine"] = json!(engine_fingerprint());
    Ok(Some((payload, value.clone())))
}

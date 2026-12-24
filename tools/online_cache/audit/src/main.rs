//! Audit of the online cache (the relay's administrator; optional: the relay confirms results by
//! itself, see relay/README.md).
//!
//! usage: audit-online-cache RELAY_URL [--out DIR --meta DIR] [--threads N] [--limit N] [--dry-run]
//!        audit-online-cache RELAY_URL --stats
//!        audit-online-cache RELAY_URL --purge-other-engines
//! The administrator token comes from CSR2_ONLINE_TOKEN (never from the command line).
//!
//! Every result of this engine that is not yet trusted (confirmed by other senders or not) is
//! recomputed here from scratch, in an empty scratch cache, exactly as the application computes it.
//! Identical, bit for bit: it becomes trusted (sent as the administrator).  Its key not the hash of
//! its payload, or the car's game data here the same as the submission's and the computation giving
//! another value or another key: it is withdrawn.  Made with other game data (another car
//! performance fingerprint): left alone.  `--stats` lists the counts per engine;
//! `--purge-other-engines` removes everything of other engines than this one.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use csr2_core::build_search::{BuildSearchConfig, BuildSearchObserver};
use csr2_core::car_repository::CarDataRepository;
use csr2_core::optimizer_request::{RequestOptions, optimize_request_with};
use csr2_core::result_cache::{ResultCache, engine_fingerprint, key_of};
use csr2_core::sweep::Mode;
use serde_json::{Value, json};

struct Quiet;
impl BuildSearchObserver for Quiet {}

struct Relay {
    url: String,
    token: String,
}

impl Relay {
    /// One administrator call through curl; the token goes in curl's config on stdin.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let mut config = format!(
            "url = {}\nrequest = {}\nheader = {}\nheader = \"Content-Type: application/json\"\nsilent\nshow-error\nmax-time = 60\n",
            q(&format!("{}{path}", self.url)),
            q(method),
            q(&format!("Authorization: Bearer {}", self.token))
        );
        if let Some(b) = body {
            config += &format!("data-binary = {}\n", q(&b.to_string()));
        }
        config += "write-out = \"\\n%{http_code}\"\n";
        let mut child = Command::new("curl")
            .args(["--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("curl: {e}"))?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(config.as_bytes())
            .map_err(|e| e.to_string())?;
        let out = child.wait_with_output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
        if !status.trim().starts_with('2') {
            return Err(format!(
                "{method} {path}: HTTP {} {} {}",
                status.trim(),
                body.trim(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        serde_json::from_str(body).map_err(|e| format!("{path}: {e}"))
    }
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Promote,
    Reject(String),
    Keep(String),
}

fn audit(repo: &CarDataRepository, s: &Value, threads: usize) -> Verdict {
    let (payload, value) = (&s["payload"], &s["value"]);
    if s["trusted"] == json!(1) {
        return Verdict::Keep("already trusted".into());
    }
    if s["key"].as_str() != Some(key_of(payload).as_str()) {
        return Verdict::Reject("the key is not the hash of its payload".into());
    }
    if payload["engine"].as_str() != Some(engine_fingerprint())
        || payload["kind"] != json!("search")
    {
        return Verdict::Reject("not a build search of this engine".into());
    }
    let (Some(car), Some(request)) = (
        value["car"].as_str(),
        value.get("request").filter(|r| r.is_object()),
    ) else {
        return Verdict::Reject("the result names no car or request".into());
    };
    match repo.performance_fingerprint(car) {
        Ok(fp) if payload["data"].as_str() == Some(fp.as_str()) => {}
        Ok(_) => return Verdict::Keep(format!("{car}: other game data than here")),
        Err(e) => return Verdict::Keep(format!("{car}: {e}")),
    }
    // the build-search policy the submission was computed with (part of its key)
    let mut config = BuildSearchConfig::default();
    if let Some(p) = payload["request"].get("_search") {
        let n = |k: &str, d: usize| p.get(k).and_then(Value::as_u64).map_or(d, |v| v as usize);
        config.finalists = n("finalists", config.finalists);
        config.max_rounds = n("max_rounds", config.max_rounds);
        config.outer = n("outer", config.outer);
        config.margin = p
            .get("margin")
            .and_then(Value::as_f64)
            .unwrap_or(config.margin);
    }
    let scratch = std::env::temp_dir().join(format!("motion-csr-audit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let cache = ResultCache::new(&scratch);
    let mut observer = Quiet;
    let mut opts = RequestOptions {
        threads,
        mode: Mode::Lanes,
        cache: &cache,
        cache_only: false,
        observer: &mut observer,
        config,
        report: false,
        input_grid: None,
    };
    let computed = optimize_request_with(repo, request, &mut opts);
    let mine = ResultCache::new(&scratch).get(payload);
    let _ = std::fs::remove_dir_all(&scratch);
    match (computed, mine) {
        (Err(e), _) => Verdict::Reject(format!("{car}: the request fails here: {e}")),
        (Ok(_), None) => Verdict::Reject(format!("{car}: the request does not give this key")),
        (Ok(_), Some(v)) if &v == value => Verdict::Promote,
        (Ok(_), Some(_)) => Verdict::Reject(format!("{car}: another result here")),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut url = None;
    let (mut out, mut meta, mut threads, mut limit, mut dry) =
        (None, None, 0usize, usize::MAX, false);
    let mut action = "audit";
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--out" => out = it.next().map(PathBuf::from),
            "--meta" => meta = it.next().map(PathBuf::from),
            "--threads" => threads = it.next().and_then(|v| v.parse().ok()).unwrap_or(0),
            "--limit" => limit = it.next().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX),
            "--dry-run" => dry = true,
            "--stats" => action = "stats",
            "--purge-other-engines" => action = "purge",
            u if url.is_none() && !u.starts_with("--") => {
                url = Some(u.trim_end_matches('/').to_string())
            }
            _ => url = None,
        }
    }
    let (Some(url), Ok(token)) = (url, std::env::var("CSR2_ONLINE_TOKEN")) else {
        eprintln!(
            "usage: audit-online-cache RELAY_URL [--out DIR --meta DIR] [--threads N] [--limit N] [--dry-run]\n(the administrator token in CSR2_ONLINE_TOKEN)"
        );
        std::process::exit(2);
    };
    let relay = Relay { url, token };
    let done = |r: Result<Value, String>| match r {
        Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1)
        }
    };
    match action {
        "stats" => return done(relay.call("GET", "/v1/admin/stats", None)),
        "purge" => {
            println!("keeping engine {}", engine_fingerprint());
            return done(relay.call(
                "POST",
                "/v1/admin/purge",
                Some(&json!({"keep": [engine_fingerprint()]})),
            ));
        }
        _ => {}
    }
    let root = csr2_core::project_paths::discover().unwrap_or_default();
    let repo = CarDataRepository::new(
        out.unwrap_or_else(|| root.join("data/out")),
        meta.unwrap_or_else(|| root.join("data/metadata")),
    )
    .unwrap_or_else(|e| {
        eprintln!("game data: {e}");
        std::process::exit(1)
    });
    let threads = if threads > 0 {
        threads
    } else {
        csr2_core::pool::default_threads()
    };
    let (mut after, mut done) = (String::new(), 0usize);
    let mut counts = [0usize; 3];
    'pages: loop {
        let page = relay
            .call(
                "GET",
                &format!(
                    "/v1/admin/candidates?engine={}&after={after}&limit=50",
                    engine_fingerprint()
                ),
                None,
            )
            .unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(1)
            });
        let list = page["candidates"].as_array().cloned().unwrap_or_default();
        if list.is_empty() {
            break;
        }
        for s in &list {
            let (key, id) = (
                s["key"].as_str().unwrap_or(""),
                s["id"].as_str().unwrap_or(""),
            );
            after = format!("{key}{id}");
            if s["trusted"] == json!(1) {
                continue;
            }
            if done >= limit {
                break 'pages;
            }
            done += 1;
            let t = std::time::Instant::now();
            let verdict = audit(&repo, s, threads);
            println!(
                "{}..{} ({} votes, {} reports): {:?} ({:.0} s)",
                &key[..12.min(key.len())],
                &id[..12.min(id.len())],
                s["votes"],
                s["rejections"],
                verdict,
                t.elapsed().as_secs_f64()
            );
            let call = match &verdict {
                Verdict::Promote => {
                    counts[0] += 1;
                    let body = json!({"engine": engine_fingerprint(), "key": key, "kind": "search",
                                      "payload": s["payload"], "value": s["value"]});
                    ("/v1/results", body)
                }
                Verdict::Reject(_) => {
                    counts[1] += 1;
                    (
                        "/v1/admin/revoke",
                        json!({"engine": engine_fingerprint(), "key": key, "id": id}),
                    )
                }
                Verdict::Keep(_) => {
                    counts[2] += 1;
                    continue;
                }
            };
            if !dry && let Err(e) = relay.call("POST", call.0, Some(&call.1)) {
                eprintln!("{e}");
            }
        }
    }
    println!(
        "{done} results: {} now trusted, {} withdrawn, {} left alone{}",
        counts[0],
        counts[1],
        counts[2],
        if dry {
            " (dry run: nothing changed)"
        } else {
            ""
        }
    );
}

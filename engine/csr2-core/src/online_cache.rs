//! Online result cache: the shared relay behind the local result cache (`relay/`).
//!
//! * Only full build searches (`kind` "search") go online: they take minutes, one lookup answers
//!   one; the per-build `cold` entries and the race caches stay local.
//! * A local miss asks the relay once (`GET /v1/results/<engine>/<key>`, a few seconds at most).
//!   The caller replays every hit exactly before it uses it (`optimizer_request`): a result that
//!   does not reproduce bit for bit is dropped, reported to the relay (`POST /v1/reports`) and the
//!   search runs locally.  A hit is kept in the local cache.
//! * A search computed here is sent to the relay in the background (`POST /v1/results`), with its
//!   full key.  The relay serves it at once (2026-12-21: `MIN_CONFIRMATIONS` 1; the replay above
//!   catches a wrong one); senders who compute the same search add votes to the same result (the
//!   engine is deterministic, so honest computers agree byte for byte).
//! * Network access is `crate::net`'s (curl, or the Android app's built-in client), as for the game
//!   data; after the first lookup that fails (no network, relay down), this run continues offline.  Nothing the user
//!   identifies is sent: the cache key (engine, car performance fingerprint, request) and the
//!   result.
//!
//! Settings (the launcher sets them from `motion_csr.json`, `online_cache`): `CSR2_ONLINE_CACHE`
//! = relay URL (unset or empty: off), `CSR2_ONLINE_UPLOAD=0` = look up only,
//! `CSR2_ONLINE_TOKEN` = administrator token (the developer's computer only).

#[cfg(not(feature = "builtin-http"))]
use std::io::Write;
#[cfg(not(feature = "builtin-http"))]
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

/// Kinds of entries that are shared.
const SHARED_KINDS: [&str; 1] = ["search"];
/// Seconds: connecting (curl uploads), a whole lookup, a whole upload (built-in client).
#[cfg(not(feature = "builtin-http"))]
const CONNECT_TIMEOUT: &str = "3";
const LOOKUP_TIMEOUT: u64 = 6;
#[cfg(feature = "builtin-http")]
const POST_TIMEOUT: u64 = 8;
/// Largest answer accepted (bytes).
const MAX_ANSWER: u64 = 262_144;

#[derive(Debug)]
pub struct Online {
    url: String,
    upload: bool,
    token: Option<String>,
    /// Set after a failed lookup: the rest of the run stays offline.
    offline: AtomicBool,
    /// Keys asked in this run (a key is asked once).
    asked: Mutex<std::collections::HashSet<String>>,
}

impl Online {
    pub fn new(url: &str, upload: bool, token: Option<String>) -> Option<Self> {
        let url = url.trim().trim_end_matches('/');
        if !(url.starts_with("https://") || url.starts_with("http://")) {
            return None;
        }
        Some(Self {
            url: url.to_string(),
            upload,
            token: token.filter(|t| !t.trim().is_empty()),
            offline: AtomicBool::new(false),
            asked: Mutex::default(),
        })
    }

    /// From `CSR2_ONLINE_CACHE`, `CSR2_ONLINE_UPLOAD` and `CSR2_ONLINE_TOKEN`.
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("CSR2_ONLINE_CACHE").ok()?;
        let upload = std::env::var("CSR2_ONLINE_UPLOAD").map_or(true, |v| v.trim() != "0");
        Self::new(&url, upload, std::env::var("CSR2_ONLINE_TOKEN").ok())
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether entries of this key payload are shared.
    pub fn shares(payload: &Value) -> bool {
        payload
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|k| SHARED_KINDS.contains(&k))
    }

    /// The relay's value for this key and the relay's id of it, if it has one.  Each key is asked
    /// once per run.
    pub fn fetch(&self, engine: &str, key: &str) -> Option<(Value, String)> {
        if self.offline.load(Ordering::Relaxed)
            || !self
                .asked
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key.to_string())
        {
            return None;
        }
        let url = format!("{}/v1/results/{engine}/{key}", self.url);
        let Ok(r) = crate::net::request("GET", &url, &[], None, LOOKUP_TIMEOUT, MAX_ANSWER) else {
            self.offline.store(true, Ordering::Relaxed);
            return None;
        };
        let body = String::from_utf8_lossy(&r.body);
        match r.status {
            200 => {
                let mut v = serde_json::from_str::<Value>(&body).ok()?;
                let id = v
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                v.get_mut("value")
                    .map(Value::take)
                    .filter(Value::is_object)
                    .map(|value| (value, id))
            }
            404 => None,
            _ => {
                self.offline.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    /// Sends a result computed here, in the background (the run does not wait for it).
    pub fn submit(&self, engine: &str, key: &str, payload: &Value, value: &Value) {
        if !self.upload {
            return;
        }
        let kind = payload.get("kind").cloned().unwrap_or(Value::Null);
        let body =
            json!({"engine": engine, "key": key, "kind": kind, "payload": payload, "value": value});
        self.post("/v1/results", &body);
    }

    /// Tells the relay that the exact replay of its result `id` for this key failed here.
    pub fn report(&self, engine: &str, key: &str, id: &str) {
        if id.len() == 64 {
            self.post(
                "/v1/reports",
                &json!({"engine": engine, "key": key, "id": id}),
            );
        }
    }

    /// One POST in the background (the run does not wait for it).
    fn post(&self, path: &str, body: &Value) {
        if self.offline.load(Ordering::Relaxed) {
            return;
        }
        let Ok(body) = serde_json::to_string(body) else {
            return;
        };
        // the built-in client (Android): at once, briefly (the optimizer is about to finish)
        #[cfg(feature = "builtin-http")]
        {
            let auth = self.token.as_ref().map(|t| format!("Bearer {t}"));
            let mut headers = vec![("Content-Type", "application/json")];
            if let Some(a) = &auth {
                headers.push(("Authorization", a.as_str()));
            }
            let url = format!("{}{path}", self.url);
            if crate::net::request(
                "POST",
                &url,
                &headers,
                Some(body.as_bytes()),
                POST_TIMEOUT,
                4096,
            )
            .is_err()
            {
                self.offline.store(true, Ordering::Relaxed);
            }
        }
        // curl: in the background, not waited for; everything through curl's config on stdin, so
        // the token never appears in a command line
        #[cfg(not(feature = "builtin-http"))]
        {
            // everything through curl's config on stdin: the token never appears in a command line
            let quote = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
            let mut config = format!(
                "url = {}\nrequest = \"POST\"\nheader = \"Content-Type: application/json\"\n",
                quote(&format!("{}{path}", self.url))
            );
            if let Some(t) = &self.token {
                config += &format!(
                    "header = {}\n",
                    quote(&format!("Authorization: Bearer {t}"))
                );
            }
            config += &format!(
                "data-binary = {}\nsilent\nconnect-timeout = {CONNECT_TIMEOUT}\nmax-time = 20\noutput = {}\n",
                quote(&body),
                quote(if cfg!(windows) { "NUL" } else { "/dev/null" })
            );
            if let Ok(mut child) = curl()
                .args(["--config", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                && let Some(mut stdin) = child.stdin.take()
            {
                let _ = stdin.write_all(config.as_bytes());
                // curl goes on by itself; it is not waited for
            }
        }
    }
}

#[cfg(not(feature = "builtin-http"))]
fn curl() -> Command {
    #[allow(unused_mut)] // the window flag is Windows-only
    let mut cmd = Command::new("curl");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_and_kinds() {
        assert!(Online::new("", true, None).is_none());
        assert!(Online::new("ftp://x", true, None).is_none());
        let o = Online::new(" https://relay.example/ ", true, Some(" ".into())).unwrap();
        assert_eq!(o.url(), "https://relay.example");
        assert!(o.token.is_none());
        assert!(Online::shares(&json!({"kind": "search"})));
        assert!(!Online::shares(&json!({"kind": "cold"})));
        assert!(!Online::shares(&json!({"kind": "fixed"})));
    }

    /// A one-connection HTTP server: answers `response` and hands back the request it got.
    fn serve(response: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let h = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut len) = (String::new(), 0usize);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                head += &line;
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            head + &String::from_utf8(body).unwrap()
        });
        (url, h)
    }

    #[test]
    fn fetch_reads_a_served_value_once() {
        let (url, h) = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 46\r\nConnection: close\r\n\r\n{\"value\":{\"value\":7.115759372711182},\"id\":\"x\"}",
        );
        let o = Online::new(&url, true, None).unwrap();
        let (e, k) = ("a".repeat(64), "b".repeat(64));
        assert_eq!(
            o.fetch(&e, &k),
            Some((json!({"value": 7.115759372711182}), "x".to_string()))
        );
        assert!(
            h.join()
                .unwrap()
                .starts_with(&format!("GET /v1/results/{e}/{k} "))
        );
        // asked once per run: no second connection (the server is gone)
        assert!(o.fetch(&e, &k).is_none());
        assert!(!o.offline.load(Ordering::Relaxed));
        // a miss is no failure
        let (url, h) =
            serve("HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        let o = Online::new(&url, true, None).unwrap();
        assert!(o.fetch(&e, &k).is_none());
        h.join().unwrap();
        assert!(!o.offline.load(Ordering::Relaxed));
        // a relay error takes the run offline
        let (url, h) = serve(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
        );
        let o = Online::new(&url, true, None).unwrap();
        assert!(o.fetch(&e, &k).is_none());
        h.join().unwrap();
        assert!(o.offline.load(Ordering::Relaxed));
    }

    /// The submission: the token in a header, the entry as JSON (quotes and backslashes intact).
    #[test]
    fn submit_sends_the_entry_and_the_token() {
        let (url, h) =
            serve("HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        let o = Online::new(&url, true, Some("secret \"token\"".into())).unwrap();
        let payload =
            json!({"kind": "search", "engine": "e", "request": {"car": "performance-v1"}});
        let value = json!({"car": "X", "note": "a\"b\\c", "value": 12.015080451965332});
        o.submit("e", "k", &payload, &value);
        let got = h.join().unwrap();
        assert!(got.starts_with("POST /v1/results "), "{got}");
        assert!(
            got.to_ascii_lowercase()
                .contains("authorization: bearer secret \"token\"\r\n"),
            "{got}"
        );
        let body: Value = serde_json::from_str(got.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(
            body,
            json!({"engine": "e", "key": "k", "kind": "search", "payload": payload, "value": value})
        );
        // look-up only: nothing is sent
        let quiet = Online::new(&url, false, None).unwrap();
        quiet.submit("e", "k", &payload, &value);
        // a failed replay is reported (also when results are not shared)
        let (url, h) =
            serve("HTTP/1.1 202 Accepted\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}");
        let id = "c".repeat(64);
        Online::new(&url, false, None)
            .unwrap()
            .report("e", "k", &id);
        let got = h.join().unwrap();
        assert!(got.starts_with("POST /v1/reports "), "{got}");
        let body: Value = serde_json::from_str(got.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body, json!({"engine": "e", "key": "k", "id": id}));
    }

    /// An unreachable relay: the lookup fails fast, and the run goes offline after it.
    #[test]
    fn unreachable_relay_goes_offline() {
        let o = Online::new("http://127.0.0.1:9", true, None).unwrap();
        let t = std::time::Instant::now();
        assert!(o.fetch(&"0".repeat(64), &"1".repeat(64)).is_none());
        assert!(t.elapsed().as_secs() < 8);
        assert!(o.offline.load(Ordering::Relaxed));
        assert!(o.fetch(&"0".repeat(64), &"2".repeat(64)).is_none());
    }
}

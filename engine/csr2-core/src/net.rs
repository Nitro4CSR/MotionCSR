//! HTTP(S) requests for the game-data download, the online cache and the update check.
//!
//! Two ways, one interface: the curl program (Windows 10+, macOS and Linux ship it), or with the
//! `builtin-http` feature a built-in client (ureq, rustls with ring, Mozilla's root certificates),
//! which the Android app uses: Android has no curl.  Proxies from the usual environment variables
//! are used either way.
//!
//! [`request`] answers every HTTP status (a 404 is an answer, not an error); `Err` means that no
//! answer came (no network, timeout, TLS failure, no curl).

/// An HTTP answer.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// One request: `GET` without a body, `POST` with one.  Redirects are followed, compressed answers
/// unpacked; at most `max_bytes` of body are accepted.
pub fn request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout_s: u64,
    max_bytes: u64,
) -> Result<Response, String> {
    imp::request(method, url, headers, body, timeout_s, max_bytes)
}

/// `GET` that must succeed (2xx): the body.
pub fn get(
    url: &str,
    headers: &[(&str, &str)],
    timeout_s: u64,
    max_bytes: u64,
) -> Result<Vec<u8>, String> {
    let r = request("GET", url, headers, None, timeout_s, max_bytes)?;
    if r.ok() {
        Ok(r.body)
    } else {
        Err(format!("GET {url}: HTTP {}", r.status))
    }
}

/// Whether the built-in client is in use (else curl).
pub const BUILTIN: bool = cfg!(feature = "builtin-http");

#[cfg(feature = "builtin-http")]
mod imp {
    use super::Response;
    use std::io::Read;
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    fn agent(timeout_s: u64) -> ureq::Agent {
        static PROVIDER: OnceLock<Arc<rustls::crypto::CryptoProvider>> = OnceLock::new();
        // ring: no cmake or assembler to build (aws-lc needs both); its only lack, post-quantum
        // key exchange, does not matter here
        #[allow(deprecated)]
        let provider = PROVIDER
            .get_or_init(|| Arc::new(rustls::crypto::ring::default_provider()))
            .clone();
        let tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .root_certs(ureq::tls::RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        ureq::Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(Duration::from_secs(timeout_s)))
            .timeout_connect(Some(Duration::from_secs(timeout_s.min(15))))
            .http_status_as_error(false)
            .build()
            .into()
    }

    pub fn request(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout_s: u64,
        max_bytes: u64,
    ) -> Result<Response, String> {
        let agent = agent(timeout_s);
        let fail = |e: ureq::Error| format!("{method} {url}: {e}");
        let mut resp = match (method, body) {
            ("GET", None) => {
                let mut r = agent.get(url);
                for (k, v) in headers {
                    r = r.header(*k, *v);
                }
                r.call().map_err(fail)?
            }
            ("POST", Some(b)) => {
                let mut r = agent.post(url);
                for (k, v) in headers {
                    r = r.header(*k, *v);
                }
                r.send(b).map_err(fail)?
            }
            _ => return Err(format!("unsupported request: {method}")),
        };
        let status = resp.status().as_u16();
        let mut out = Vec::new();
        resp.body_mut()
            .as_reader()
            .take(max_bytes + 1)
            .read_to_end(&mut out)
            .map_err(|e| format!("{method} {url}: {e}"))?;
        if out.len() as u64 > max_bytes {
            return Err(format!(
                "{method} {url}: answer larger than {max_bytes} bytes"
            ));
        }
        Ok(Response { status, body: out })
    }
}

#[cfg(not(feature = "builtin-http"))]
mod imp {
    use super::Response;
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn request(
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
        timeout_s: u64,
        max_bytes: u64,
    ) -> Result<Response, String> {
        // everything through curl's config on standard input: no header value (a token) appears
        // in a command line; the body follows in a file curl reads
        let q = |s: &str| format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
        let mut config = format!(
            "url = {}\nrequest = {}\nsilent\nshow-error\nlocation\ncompressed\nmax-time = {timeout_s}\nconnect-timeout = {}\nmax-filesize = {max_bytes}\nwrite-out = \"\\n%{{http_code}}\"\n",
            q(url),
            q(method),
            timeout_s.min(15)
        );
        for (k, v) in headers {
            config += &format!("header = {}\n", q(&format!("{k}: {v}")));
        }
        let body_file = match body {
            Some(b) => {
                let f = std::env::temp_dir().join(format!(
                    "motion-csr-http-{}-{:?}.tmp",
                    std::process::id(),
                    std::thread::current().id()
                ));
                std::fs::write(&f, b).map_err(|e| format!("{method} {url}: {e}"))?;
                config += &format!("data-binary = {}\n", q(&format!("@{}", f.display())));
                Some(f)
            }
            None => None,
        };
        let run = || -> Result<std::process::Output, String> {
            #[allow(unused_mut)]
            let mut cmd = Command::new("curl");
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            let mut child = cmd
                .args(["--config", "-"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("cannot run curl ({e})"))?;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(config.as_bytes())
                .map_err(|e| e.to_string())?;
            child.wait_with_output().map_err(|e| e.to_string())
        };
        let out = run();
        if let Some(f) = body_file {
            let _ = std::fs::remove_file(f);
        }
        let out = out?;
        if !out.status.success() {
            return Err(format!(
                "{method} {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let text = out.stdout;
        let split = text.iter().rposition(|&b| b == b'\n').unwrap_or(0);
        let status: u16 = String::from_utf8_lossy(&text[split..])
            .trim()
            .parse()
            .unwrap_or(0);
        if status == 0 {
            return Err(format!(
                "{method} {url}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(Response {
            status,
            body: text[..split].to_vec(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-connection HTTP server answering `response`; hands back the request it got.
    fn serve(response: Vec<u8>) -> (String, std::thread::JoinHandle<String>) {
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
            stream.write_all(&response).unwrap();
            head + &String::from_utf8(body).unwrap()
        });
        (url, h)
    }

    fn answer(status: &str, body: &[u8]) -> Vec<u8> {
        let mut r = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        r.extend_from_slice(body);
        r
    }

    #[test]
    fn get_post_status_and_binary_bodies() {
        // a binary body (newlines and a zero byte) comes back intact
        let bin: Vec<u8> = (0u8..=255).chain([b'\n', 0, b'\n']).collect();
        let (url, h) = serve(answer("200 OK", &bin));
        let r = request(
            "GET",
            &format!("{url}/x?a=1"),
            &[("X-Test", "a \"b\"")],
            None,
            10,
            1 << 20,
        )
        .unwrap();
        assert_eq!((r.status, r.body), (200, bin));
        let got = h.join().unwrap();
        assert!(got.starts_with("GET /x?a=1 "), "{got}");
        assert!(
            got.to_ascii_lowercase().contains("x-test: a \"b\"\r\n"),
            "{got}"
        );
        // a 404 is an answer
        let (url, h) = serve(answer("404 Not Found", b"{}"));
        let r = request("GET", &url, &[], None, 10, 1024).unwrap();
        assert_eq!(r.status, 404);
        assert!(!r.ok());
        h.join().unwrap();
        assert!(get(&url, &[], 2, 1024).is_err(), "the server is gone");
        // POST with a body
        let (url, h) = serve(answer("201 Created", b"ok"));
        let r = request(
            "POST",
            &url,
            &[("Content-Type", "application/json")],
            Some(b"{\"a\":\"x\\\"y\"}"),
            10,
            1024,
        )
        .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (201, b"ok".as_slice()));
        let got = h.join().unwrap();
        assert!(got.starts_with("POST / "), "{got}");
        assert!(got.ends_with("\r\n\r\n{\"a\":\"x\\\"y\"}"), "{got}");
        // too large
        let (url, h) = serve(answer("200 OK", &[7u8; 5000]));
        assert!(request("GET", &url, &[], None, 10, 1000).is_err());
        let _ = h.join();
        // nothing listening: no answer
        assert!(request("GET", "http://127.0.0.1:9/", &[], None, 3, 1024).is_err());
    }
}

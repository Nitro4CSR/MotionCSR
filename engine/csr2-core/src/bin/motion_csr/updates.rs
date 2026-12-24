//! Update check: the newest release of the chosen channel on GitHub (`releases` of [`REPO`]).
//!
//! Versions: a release is `MAJOR.MINOR.PATCH` (chosen when it is made, `.github/workflows/
//! release.yml`), a nightly `MAJOR.MINOR.PATCH-nightly.N` (made for every commit,
//! `nightly.yml`): the next patch version and the number of commits since the last release, so a
//! nightly sorts after the release it builds on and before the release it leads to.  The Stable
//! channel looks at releases only, the Nightly channel at both.  A development build (no version
//! stamped in) never counts as outdated.
//!
//! A newer version is downloaded and installed by `self_update` (2026-12-20).

use serde_json::Value;

/// The repository whose releases are checked.
pub const REPO: &str = "Nitro4CSR/MotionCSR";

/// The release asset for this platform and architecture (`.github/workflows/package.yml` names them).
pub fn asset_name() -> &'static str {
    let arm = cfg!(target_arch = "aarch64");
    if cfg!(target_os = "android") {
        // one APK per ABI (2026-12-21)
        if arm {
            "MotionCSR-android-arm64.apk"
        } else {
            "MotionCSR-android-x86_64.apk"
        }
    } else if cfg!(windows) {
        if arm {
            "MotionCSR-windows-arm64.zip"
        } else {
            "MotionCSR-windows-x64.zip"
        }
    } else if cfg!(target_os = "macos") {
        // one universal file: Intel and Apple Silicon
        "MotionCSR-macos.zip"
    } else if arm {
        "MotionCSR-linux-arm64.tar.gz"
    } else {
        "MotionCSR-linux-x64.tar.gz"
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Stable,
    Nightly,
}

impl Channel {
    pub fn name(self) -> &'static str {
        match self {
            Channel::Stable => "stable",
            Channel::Nightly => "nightly",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Channel::Stable => "Stable",
            Channel::Nightly => "Nightly",
        }
    }
    pub fn parse(s: &str) -> Option<Channel> {
        match s.trim().to_ascii_lowercase().as_str() {
            "stable" => Some(Channel::Stable),
            "nightly" => Some(Channel::Nightly),
            _ => None,
        }
    }
}

/// A version: (major, minor, patch) and the nightly number (`None` for a release, which sorts
/// after every nightly of the same core).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    core: (u64, u64, u64),
    nightly: Option<u64>,
}

impl Version {
    /// `1.2.3`, `v1.2.3`, `1.2.4-nightly.17`; anything else is not a version.
    pub fn parse(s: &str) -> Option<Version> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        let mut it = core.split('.').map(|p| {
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse::<u64>().ok())
                .flatten()
        });
        let core = (it.next()??, it.next()??, it.next()??);
        if it.next().is_some() {
            return None;
        }
        let nightly = match pre {
            None => None,
            Some(p) => Some(p.strip_prefix("nightly.")?.parse::<u64>().ok()?),
        };
        Some(Version { core, nightly })
    }
    pub fn is_nightly(&self) -> bool {
        self.nightly.is_some()
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        // a release after every nightly of its core
        let rank = |n: Option<u64>| n.map_or((1, 0), |n| (0, n));
        (self.core, rank(self.nightly)).cmp(&(o.core, rank(o.nightly)))
    }
}

/// A release on GitHub.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// the tag without its `v`
    pub version: String,
    pub nightly: bool,
    /// the release page
    pub page: String,
    /// this platform's download, or the release page when the release has none
    pub download: String,
    /// this platform's file and the release's `SHA256SUMS.txt` (self_update)
    pub asset: Option<String>,
    pub checksums: Option<String>,
}

/// The newest release of `channel` in a GitHub `releases` list (newest first or not).
pub fn newest(releases: &Value, channel: Channel) -> Option<Release> {
    releases
        .as_array()?
        .iter()
        .filter(|r| r["draft"] != Value::Bool(true))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            let v = Version::parse(tag)?;
            if channel == Channel::Stable
                && (v.is_nightly() || r["prerelease"] == Value::Bool(true))
            {
                return None;
            }
            let page = r["html_url"].as_str().unwrap_or("").to_string();
            let file = |name: &str| {
                r["assets"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|a| a["name"].as_str() == Some(name))
                    .and_then(|a| a["browser_download_url"].as_str())
                    .map(str::to_string)
            };
            let asset = file(asset_name());
            let checksums = file("SHA256SUMS.txt");
            let download = asset.clone().unwrap_or_else(|| page.clone());
            Some((
                v.clone(),
                Release {
                    version: tag.trim_start_matches('v').to_string(),
                    nightly: v.is_nightly(),
                    page,
                    download,
                    asset,
                    checksums,
                },
            ))
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, r)| r)
}

/// Asks GitHub for the newest release of `channel` (`None`: no release yet).
pub fn check(channel: Channel, current: &str) -> Result<Option<Release>, String> {
    // CSR2_UPDATE_API: another releases list in GitHub's format (tests)
    let url = std::env::var("CSR2_UPDATE_API")
        .unwrap_or_else(|_| format!("https://api.github.com/repos/{REPO}/releases?per_page=40"));
    let agent = format!("Motion-CSR/{current}");
    let r = csr2_core::net::request(
        "GET",
        &url,
        &[
            ("Accept", "application/vnd.github+json"),
            ("X-GitHub-Api-Version", "2022-11-28"),
            ("User-Agent", &agent),
        ],
        None,
        20,
        4 << 20,
    )?;
    match r.status {
        200 => {}
        // no repository (yet) or no release: nothing newer
        404 => return Ok(None),
        403 | 429 => return Err("GitHub's rate limit is used up for now".into()),
        s => return Err(format!("GitHub answered HTTP {s}")),
    }
    let list: Value =
        serde_json::from_slice(&r.body).map_err(|e| format!("GitHub's answer: {e}"))?;
    Ok(newest(&list, channel))
}

/// Whether `latest` is newer than the running version (`current`; a development build never is).
pub fn is_newer(latest: &Release, current: &str) -> bool {
    match (Version::parse(&latest.version), Version::parse(current)) {
        (Some(l), Some(c)) => l > c,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_order_like_releases() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("1.0.0") > v("1.0.0-nightly.999"));
        assert!(v("1.0.1-nightly.1") > v("1.0.0"));
        assert!(v("1.0.1-nightly.10") > v("1.0.1-nightly.9"));
        assert!(v("v1.10.0") > v("1.9.9"));
        assert_eq!(v("v2.0.0"), v("2.0.0"));
        for bad in [
            "dev",
            "1.0",
            "1.0.0.0",
            "1.0.0-rc.1",
            "1.0.0-nightly",
            "1.0.0-nightly.x",
            "1.a.0",
            "",
        ] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn newest_per_channel_and_platform_asset() {
        let rel = |tag: &str, pre: bool| {
            json!({"tag_name": tag, "prerelease": pre, "draft": false,
                   "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
                   "assets": [{"name": asset_name(), "browser_download_url": format!("https://dl/{tag}")},
                              {"name": "SHA256SUMS.txt", "browser_download_url": format!("https://dl/sums/{tag}")},
                              {"name": "other.zip", "browser_download_url": "https://dl/other"}]})
        };
        let list = json!([
            rel("v1.1.1-nightly.3", true),
            rel("v1.1.0", false),
            rel("v1.0.1-nightly.9", true),
            rel("v1.0.0", false),
            {"tag_name": "v9.9.9", "draft": true, "prerelease": false},
            {"tag_name": "weird", "prerelease": false, "draft": false},
        ]);
        let s = newest(&list, Channel::Stable).unwrap();
        assert_eq!((s.version.as_str(), s.nightly), ("1.1.0", false));
        assert_eq!(s.download, "https://dl/v1.1.0");
        assert_eq!(s.asset.as_deref(), Some("https://dl/v1.1.0"));
        assert_eq!(s.checksums.as_deref(), Some("https://dl/sums/v1.1.0"));
        let n = newest(&list, Channel::Nightly).unwrap();
        assert_eq!((n.version.as_str(), n.nightly), ("1.1.1-nightly.3", true));
        // the Nightly channel also gets a release newer than its nightlies
        let mut l2 = list.as_array().unwrap().clone();
        l2.push(rel("v1.1.1", false));
        assert_eq!(
            newest(&json!(l2), Channel::Nightly).unwrap().version,
            "1.1.1"
        );
        // no asset for this platform: the release page
        let bare = json!([{"tag_name": "v2.0.0", "prerelease": false, "html_url": "https://page", "assets": []}]);
        assert_eq!(
            newest(&bare, Channel::Stable).unwrap().download,
            "https://page"
        );
        assert!(newest(&json!([]), Channel::Stable).is_none());
        assert!(is_newer(&s, "1.0.0"));
        assert!(is_newer(&s, "1.1.0-nightly.4"));
        assert!(!is_newer(&s, "1.1.0"));
        assert!(!is_newer(&s, "dev"));
    }
}

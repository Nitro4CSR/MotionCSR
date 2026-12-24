//! Installing updates (2026-12-20).  A newer release of the update channel (`updates`) is
//! downloaded in the background, checked against the release's `SHA256SUMS.txt` and unpacked into
//! `update/` of the data folder (the state folder on Android):
//!
//! ```text
//! update/<version>/MotionCSR.exe, optimize.exe      (Windows; Linux: MotionCSR, optimize;
//!                                                    macOS: MotionCSR-macos, optimize-macos;
//!                                                    Android: MotionCSR-android-<abi>.apk)
//! update/ready.json   {"version": "<version>"}      written last: the update is complete
//! ```
//!
//! It is installed when the Update button is pressed (once no optimization runs) or at the next
//! start: the launcher and the optimizer beside it are replaced and the launcher starts again
//! with the same arguments.  Windows cannot overwrite a running program but can rename it: the
//! old files become `*.old` and are deleted at the next start.  The Android app installs the APK
//! itself (system installer, `Updater.java`).  A development build never updates itself.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::updates::{Release, Version, asset_name};

const MAX_PACKAGE: u64 = 256 << 20;
const READY: &str = "ready.json";

/// The files of this platform's package: (name in the package, role).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Launcher,
    Optimizer,
    Apk,
}

pub fn package_files() -> &'static [(&'static str, Role)] {
    if cfg!(target_os = "android") {
        // the release file of this ABI, as it is (updates::asset_name)
        if cfg!(target_arch = "aarch64") {
            &[("MotionCSR-android-arm64.apk", Role::Apk)]
        } else {
            &[("MotionCSR-android-x86_64.apk", Role::Apk)]
        }
    } else if cfg!(windows) {
        &[
            ("MotionCSR.exe", Role::Launcher),
            ("optimize.exe", Role::Optimizer),
        ]
    } else if cfg!(target_os = "macos") {
        &[
            ("MotionCSR-macos", Role::Launcher),
            ("optimize-macos", Role::Optimizer),
        ]
    } else {
        &[("MotionCSR", Role::Launcher), ("optimize", Role::Optimizer)]
    }
}

/// The version waiting in `dir` (`update/`), complete and newer than `current`.
pub fn ready(dir: &Path, current: &str) -> Option<String> {
    let v: Value = serde_json::from_slice(&fs::read(dir.join(READY)).ok()?).ok()?;
    let version = v["version"].as_str()?.to_string();
    let newer = matches!(
        (Version::parse(&version), Version::parse(current)),
        (Some(n), Some(c)) if n > c
    );
    let complete = package_files()
        .iter()
        .all(|(name, _)| dir.join(&version).join(name).is_file());
    (newer && complete).then_some(version)
}

/// Removes what an earlier update left: the staged files of this or an older version and, on
/// Windows, the renamed old programs.
pub fn clean_up(dir: &Path, current: &str, exe: &Path, optimizer: &Path) {
    if dir.exists() && ready(dir, current).is_none() {
        let _ = fs::remove_dir_all(dir);
    }
    for p in [exe, optimizer] {
        let _ = fs::remove_file(old_name(p));
    }
}

fn old_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".old");
    PathBuf::from(s)
}

/// Downloads `release` for this platform into `dir` and checks it.  Returns the version.
pub fn download(dir: &Path, release: &Release, agent: &str) -> Result<String, String> {
    let asset = release
        .asset
        .as_deref()
        .ok_or_else(|| format!("release {} has no {}", release.version, asset_name()))?;
    let sums = release
        .checksums
        .as_deref()
        .ok_or_else(|| format!("release {} has no SHA256SUMS.txt", release.version))?;
    let headers = [("User-Agent", agent)];
    let sums = csr2_core::net::get(sums, &headers, 60, 1 << 20)?;
    let want = checksum_for(&String::from_utf8_lossy(&sums), asset_name())
        .ok_or_else(|| format!("SHA256SUMS.txt names no {}", asset_name()))?;
    let package = csr2_core::net::get(asset, &headers, 900, MAX_PACKAGE)?;
    let got = csr2_core::sha256::sha256_hex(&package);
    if !got.eq_ignore_ascii_case(&want) {
        return Err(format!(
            "{}: checksum mismatch (download damaged or changed)",
            asset_name()
        ));
    }
    let files = unpack(asset_name(), &package)?;
    // write into a fresh folder, then mark it ready
    let target = dir.join(&release.version);
    let _ = fs::remove_file(dir.join(READY));
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    for (name, _) in package_files() {
        let bytes = files
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, b)| b)
            .ok_or_else(|| format!("{} contains no {name}", asset_name()))?;
        let p = target.join(name);
        fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    let tmp = dir.join("ready.json.tmp");
    fs::write(&tmp, json!({"version": release.version}).to_string())
        .and_then(|()| fs::rename(&tmp, dir.join(READY)))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    Ok(release.version.clone())
}

/// The SHA-256 of `name` in a `sha256sum` listing (`<hex>  <name>`, or `<hex> *<name>`).
pub fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.trim().split_once(char::is_whitespace)?;
        let file = file.trim_start().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// The files of a package: an APK as it is, the files of a zip or a tar.gz (folders flattened).
pub fn unpack(name: &str, bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if name.ends_with(".apk") {
        Ok(vec![(name.to_string(), bytes.to_vec())])
    } else if name.ends_with(".zip") {
        unzip(bytes)
    } else if name.ends_with(".tar.gz") {
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut tar)
            .map_err(|e| format!("{name}: {e}"))?;
        untar(&tar)
    } else {
        Err(format!("{name}: unknown package type"))
    }
}

fn le16(b: &[u8], at: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?).into())
}

fn le32(b: &[u8], at: usize) -> Option<usize> {
    usize::try_from(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?)).ok()
}

/// The regular files of a zip (stored or deflated, CRC-checked; no zip64).
fn unzip(b: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let bad = || "damaged zip".to_string();
    let eocd = (0..b.len().saturating_sub(21))
        .rev()
        .take(66 * 1024)
        .find(|&i| b[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]))
        .ok_or_else(bad)?;
    let count = le16(b, eocd + 10).ok_or_else(bad)?;
    let mut at = le32(b, eocd + 16).ok_or_else(bad)?;
    let mut out = Vec::new();
    for _ in 0..count {
        if !b
            .get(at..)
            .is_some_and(|r| r.starts_with(&[0x50, 0x4b, 0x01, 0x02]))
        {
            return Err(bad());
        }
        let method = le16(b, at + 10).ok_or_else(bad)?;
        let crc = le32(b, at + 16).ok_or_else(bad)?;
        let csize = le32(b, at + 20).ok_or_else(bad)?;
        let usize_ = le32(b, at + 24).ok_or_else(bad)?;
        let (nlen, xlen, clen) = (
            le16(b, at + 28).ok_or_else(bad)?,
            le16(b, at + 30).ok_or_else(bad)?,
            le16(b, at + 32).ok_or_else(bad)?,
        );
        let local = le32(b, at + 42).ok_or_else(bad)?;
        let name =
            String::from_utf8_lossy(b.get(at + 46..at + 46 + nlen).ok_or_else(bad)?).into_owned();
        at += 46 + nlen + xlen + clen;
        if name.ends_with('/') {
            continue;
        }
        if !b
            .get(local..)
            .is_some_and(|r| r.starts_with(&[0x50, 0x4b, 0x03, 0x04]))
        {
            return Err(bad());
        }
        let start = local
            + 30
            + le16(b, local + 26).ok_or_else(bad)?
            + le16(b, local + 28).ok_or_else(bad)?;
        let raw = b.get(start..start + csize).ok_or_else(bad)?;
        let data = match method {
            0 => raw.to_vec(),
            8 => {
                let mut d = Vec::with_capacity(usize_);
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut d)
                    .map_err(|e| format!("{name}: {e}"))?;
                d
            }
            m => return Err(format!("{name}: unsupported zip method {m}")),
        };
        let mut c = flate2::Crc::new();
        c.update(&data);
        if data.len() != usize_ || c.sum() as usize != crc {
            return Err(format!("{name}: damaged in the zip"));
        }
        let base = name.rsplit('/').next().unwrap_or(&name).to_string();
        out.push((base, data));
    }
    Ok(out)
}

/// The regular files of a tar (ustar or GNU; folders flattened).
fn untar(b: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(h) = b.get(at..at + 512) {
        if h.iter().all(|&x| x == 0) {
            break;
        }
        let text = |r: std::ops::Range<usize>| {
            let f = &h[r];
            let end = f.iter().position(|&x| x == 0).unwrap_or(f.len());
            String::from_utf8_lossy(&f[..end]).trim().to_string()
        };
        let size =
            usize::from_str_radix(&text(124..136), 8).map_err(|_| "damaged tar".to_string())?;
        let kind = h[156];
        let name = text(0..100);
        let data = b.get(at + 512..at + 512 + size).ok_or("damaged tar")?;
        if kind == b'0' || kind == 0 {
            let base = name.rsplit('/').next().unwrap_or(&name).to_string();
            out.push((base, data.to_vec()));
        }
        at += 512 + size.div_ceil(512) * 512;
    }
    Ok(out)
}

/// Replaces the launcher `exe` and the optimizer with the files staged for `version` in `dir`.
/// On failure the old programs are put back.
pub fn install(dir: &Path, version: &str, exe: &Path, optimizer: &Path) -> Result<(), String> {
    let src = dir.join(version);
    let mut done: Vec<PathBuf> = Vec::new();
    let mut result = Ok(());
    for (name, role) in package_files() {
        let target = match role {
            Role::Launcher => exe,
            Role::Optimizer => optimizer,
            Role::Apk => return Err("the Android app installs its update itself".into()),
        };
        if let Err(e) = replace(&src.join(name), target) {
            result = Err(format!("{}: {e}", target.display()));
            break;
        }
        done.push(target.to_path_buf());
    }
    if result.is_err() {
        // put back what was replaced already
        for t in done {
            let old = old_name(&t);
            if old.exists() {
                let _ = fs::remove_file(&t);
                let _ = fs::rename(&old, &t);
            }
        }
    }
    result
}

/// `target` becomes a copy of `new`: the old file is renamed to `<target>.old` (Windows can rename
/// a running program, not overwrite it), the new one is copied beside it and renamed into place.
fn replace(new: &Path, target: &Path) -> std::io::Result<()> {
    let old = old_name(target);
    let tmp = {
        let mut s = target.as_os_str().to_owned();
        s.push(".new");
        PathBuf::from(s)
    };
    let _ = fs::remove_file(&tmp);
    fs::copy(new, &tmp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    }
    let _ = fs::remove_file(&old);
    if target.exists() {
        fs::rename(target, &old)?;
    }
    if let Err(e) = fs::rename(&tmp, target) {
        let _ = fs::rename(&old, target);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Starts the installed launcher again with the arguments of this one and ends this process
/// (Linux and macOS: replaces it).  `MOTION_CSR_UPDATED` tells the new one what happened.
pub fn restart(exe: &Path, from: &str) -> String {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(&args).env("MOTION_CSR_UPDATED", from);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec();
        format!("could not start {}: {e}", exe.display())
    }
    #[cfg(not(unix))]
    {
        match cmd.spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => format!("could not start {}: {e}", exe.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
        // a minimal zip writer for the test (stored or deflated entries)
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data, deflate) in files {
            let mut c = flate2::Crc::new();
            c.update(data);
            let body = if *deflate {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(data).unwrap();
                e.finish().unwrap()
            } else {
                data.to_vec()
            };
            let off = out.len() as u32;
            let method: u16 = if *deflate { 8 } else { 0 };
            let mut h = vec![0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0];
            h.extend(method.to_le_bytes());
            h.extend([0, 0, 0, 0]);
            h.extend(c.sum().to_le_bytes());
            h.extend((body.len() as u32).to_le_bytes());
            h.extend((data.len() as u32).to_le_bytes());
            h.extend((name.len() as u16).to_le_bytes());
            h.extend([0, 0]);
            h.extend(name.as_bytes());
            out.extend(&h);
            out.extend(&body);
            let mut d = vec![0x50, 0x4b, 0x01, 0x02, 20, 3, 20, 0, 0, 0];
            d.extend(method.to_le_bytes());
            d.extend([0, 0, 0, 0]);
            d.extend(c.sum().to_le_bytes());
            d.extend((body.len() as u32).to_le_bytes());
            d.extend((data.len() as u32).to_le_bytes());
            d.extend((name.len() as u16).to_le_bytes());
            d.extend([0; 12]);
            d.extend(off.to_le_bytes());
            d.extend(name.as_bytes());
            central.extend(d);
        }
        let cd_off = out.len() as u32;
        out.extend(&central);
        let mut e = vec![0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0];
        e.extend((files.len() as u16).to_le_bytes());
        e.extend((files.len() as u16).to_le_bytes());
        e.extend((central.len() as u32).to_le_bytes());
        e.extend(cd_off.to_le_bytes());
        e.extend([0, 0]);
        out.extend(e);
        out
    }

    #[test]
    fn unpacks_zip_and_tar_gz() {
        let big = vec![7u8; 100_000];
        let z = zip_of(&[
            ("Motion CSR.app/", b"", false),
            ("MotionCSR.exe", &big, true),
            ("sub/optimize.exe", b"opt", false),
        ]);
        let f = unpack("x.zip", &z).unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0], ("MotionCSR.exe".to_string(), big.clone()));
        assert_eq!(f[1], ("optimize.exe".to_string(), b"opt".to_vec()));
        // damaged data
        let mut bad = z.clone();
        let i = bad.len() / 3;
        bad[i] ^= 0xff;
        assert!(unpack("x.zip", &bad).is_err());
        // tar.gz with an entry of exactly 512 bytes and one in a folder
        let mut tar = Vec::new();
        for (name, data) in [
            ("MotionCSR", vec![1u8; 512]),
            ("dir/optimize", vec![2u8; 700]),
        ] {
            let mut h = [0u8; 512];
            h[..name.len()].copy_from_slice(name.as_bytes());
            let size = format!("{:011o}\0", data.len());
            h[124..136].copy_from_slice(size.as_bytes());
            h[156] = b'0';
            tar.extend(h);
            tar.extend(&data);
            tar.extend(vec![0u8; data.len().div_ceil(512) * 512 - data.len()]);
        }
        tar.extend([0u8; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&tar).unwrap();
        let f = unpack("x.tar.gz", &gz.finish().unwrap()).unwrap();
        assert_eq!(f[0], ("MotionCSR".to_string(), vec![1u8; 512]));
        assert_eq!(f[1], ("optimize".to_string(), vec![2u8; 700]));
    }

    #[test]
    fn checksums_from_sha256sum_listings() {
        let h = "ab".repeat(32);
        let sums = format!(
            "{h}  MotionCSR-linux-x64.tar.gz\n{}  MotionCSR-macos.zip\n",
            "cd".repeat(32)
        );
        assert_eq!(
            checksum_for(&sums, "MotionCSR-linux-x64.tar.gz"),
            Some(h.clone())
        );
        assert_eq!(
            checksum_for(&format!("{} *a.zip", h.to_uppercase()), "a.zip"),
            Some(h)
        );
        assert_eq!(checksum_for(&sums, "MotionCSR-android-arm64.apk"), None);
        assert_eq!(checksum_for("xyz  a.zip", "a.zip"), None);
    }

    #[test]
    fn install_replaces_and_rolls_back() {
        let d = std::env::temp_dir().join(format!("mcsr_selfupdate_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let stage = d.join("update");
        let bin = d.join("bin");
        fs::create_dir_all(stage.join("1.2.0")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        let (exe, opt) = (bin.join("launcher"), bin.join("opt"));
        fs::write(&exe, b"old launcher").unwrap();
        fs::write(&opt, b"old optimizer").unwrap();
        if package_files().iter().any(|f| f.1 == Role::Apk) {
            return;
        }
        for (name, role) in package_files() {
            let text = if *role == Role::Launcher {
                "new launcher"
            } else {
                "new optimizer"
            };
            fs::write(stage.join("1.2.0").join(name), text).unwrap();
        }
        // not ready until ready.json, never for an older or equal version
        assert_eq!(ready(&stage, "1.1.0"), None);
        fs::write(stage.join(READY), r#"{"version":"1.2.0"}"#).unwrap();
        assert_eq!(ready(&stage, "1.1.0").as_deref(), Some("1.2.0"));
        assert_eq!(ready(&stage, "1.2.0"), None);
        assert_eq!(ready(&stage, "dev"), None);
        install(&stage, "1.2.0", &exe, &opt).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new launcher");
        assert_eq!(fs::read(&opt).unwrap(), b"new optimizer");
        assert_eq!(fs::read(old_name(&exe)).unwrap(), b"old launcher");
        // after the restart: the staged files and the old programs go
        clean_up(&stage, "1.2.0", &exe, &opt);
        assert!(!stage.exists() && !old_name(&exe).exists() && !old_name(&opt).exists());
        // a missing file in the package: nothing changes
        fs::create_dir_all(stage.join("1.3.0")).unwrap();
        fs::write(stage.join("1.3.0").join(package_files()[0].0), "newer").unwrap();
        assert!(install(&stage, "1.3.0", &exe, &opt).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"new launcher");
        assert_eq!(fs::read(&opt).unwrap(), b"new optimizer");
        let _ = fs::remove_dir_all(&d);
    }
}

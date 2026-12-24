//! Embeds the engine fingerprint used by the result cache.
//!
//! CSR2_ENGINE_FINGERPRINT = SHA-256 over what can change a result (`engine_scope.rs`): the
//! simulation's source files, the `Cargo.toml` entries of the crates it uses, their resolved
//! versions in `Cargo.lock` (with their dependencies) and the release profile.  It depends only on
//! that content, so identical simulation code gives identical cache keys on every machine and
//! compiler (results are bit-identical by construction and enforced by the golden tests), and a
//! change to the launcher, the web UI, the downloader or the package version keeps every cached
//! result.

#[path = "src/sha256.rs"]
#[allow(dead_code)]
mod sha256;

#[path = "engine_scope.rs"]
mod engine_scope;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect(&p, out);
        } else if p.extension().is_some_and(|e| e == "rs") {
            out.push(p);
        }
    }
}

/// `[section]` name and lines of a TOML file, in file order.
fn sections(text: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = vec![(String::new(), Vec::new())];
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            out.push((t.to_string(), Vec::new()));
        } else if !t.is_empty() && !t.starts_with('#') {
            out.last_mut().unwrap().1.push(t.to_string());
        }
    }
    out
}

/// The dependency lines of the simulation crates in this crate's `Cargo.toml` (requirement and
/// features), with the section each is in.
fn manifest_deps(manifest: &str) -> String {
    let mut out = String::new();
    for (name, lines) in sections(manifest) {
        if !name.ends_with("dependencies]") || name == "[build-dependencies]" {
            continue;
        }
        for line in lines {
            let dep = line.split('=').next().unwrap_or("").trim();
            if engine_scope::SIM_DEPS.contains(&dep) {
                out.push_str(&name);
                out.push(' ');
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out
}

/// The release profile of the workspace manifest.
fn release_profile(workspace: &str) -> String {
    sections(workspace)
        .into_iter()
        .filter(|(n, _)| n == "[profile.release]")
        .flat_map(|(_, l)| l)
        .map(|l| l + "\n")
        .collect()
}

/// The `Cargo.lock` packages of the simulation crates and everything they depend on, as
/// "name version checksum" lines.
fn locked_deps(lock: &str) -> String {
    // name -> [(version, checksum, dependencies)]
    let mut pkgs: BTreeMap<String, Vec<(String, String, Vec<String>)>> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let field = |k: &str| {
            block
                .lines()
                .find_map(|l| l.strip_prefix(k).and_then(|r| r.trim().strip_prefix('=')))
                .map(|v| v.trim().trim_matches('"').to_string())
                .unwrap_or_default()
        };
        let deps = block
            .split("dependencies = [")
            .nth(1)
            .and_then(|r| r.split(']').next())
            .map(|r| {
                r.split(',')
                    .map(|d| d.trim().trim_matches('"').to_string())
                    .filter(|d| !d.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        pkgs.entry(field("name "))
            .or_default()
            .push((field("version "), field("checksum "), deps));
    }
    let mut todo: Vec<String> = engine_scope::SIM_DEPS
        .iter()
        .map(|d| d.to_string())
        .collect();
    let mut seen = BTreeSet::new();
    while let Some(dep) = todo.pop() {
        // "name" or "name version" (or "name version (source)")
        let mut it = dep.split_whitespace();
        let name = it.next().unwrap_or("").to_string();
        let version = it.next();
        for (v, sum, deps) in pkgs.get(&name).into_iter().flatten() {
            if version.is_none_or(|x| x == v) && seen.insert(format!("{name} {v} {sum}")) {
                todo.extend(deps.iter().cloned());
            }
        }
    }
    seen.into_iter().map(|l| l + "\n").collect()
}

fn main() {
    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let mut files = Vec::new();
    collect(&root.join("src"), &mut files);
    let mut rel: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|p| {
            let r = p
                .strip_prefix(root.join("src"))
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            (!engine_scope::not_simulation(&r)).then_some((r, p))
        })
        .collect();
    rel.sort();
    let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_default();
    let mut h = sha256::Sha256::new();
    h.update(b"csr2-engine-fingerprint-v2\0");
    for (name, path) in &rel {
        // line endings do not count (a Windows checkout may have CRLF)
        let bytes: Vec<u8> = read(path).replace("\r\n", "\n").into_bytes();
        h.update(name.as_bytes());
        h.update(&[0]);
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    }
    for part in [
        // (TOML lines are compared trimmed, without CR)
        manifest_deps(&read(&root.join("Cargo.toml"))),
        locked_deps(&read(&root.join("../Cargo.lock"))),
        release_profile(&read(&root.join("../Cargo.toml"))),
    ] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    println!("cargo:rustc-env=CSR2_ENGINE_FINGERPRINT={}", h.hex());
    println!(
        "cargo:rustc-env=CSR2_ENGINE_FINGERPRINT_FILES={}",
        rel.len()
    );
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=../Cargo.lock");
    println!("cargo:rerun-if-changed=../Cargo.toml");
    println!("cargo:rerun-if-changed=engine_scope.rs");
    // the version release builds carry (src/bin/motion_csr.rs, VERSION)
    println!("cargo:rerun-if-env-changed=MOTION_CSR_VERSION");
    println!("cargo:rerun-if-changed=motion-csr.rc");
    println!("cargo:rerun-if-changed=motion-csr.manifest");
    println!("cargo:rerun-if-changed=csr2-optimize.rc");
    println!("cargo:rerun-if-changed=../../app_icon.ico");

    // The icon and manifest are Windows resources: only for Windows targets (a Linux build on a
    // Windows host, `build_motion_csr_linux.bat`, must not link the Windows resource library).
    // The optimizer (optimize.exe) gets the same icon, without the launcher's manifest.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        // what the programs are, for Explorer's Details and the administrator prompt (2026-12-24)
        for (bin, file, description) in [
            ("motion-csr", "MotionCSR.exe", "Motion CSR"),
            ("csr2-optimize", "optimize.exe", "Motion CSR optimizer"),
        ] {
            let own = read(&root.join(format!("{bin}.rc")));
            let rc = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(format!("{bin}.rc"));
            std::fs::write(&rc, own + &version_info(file, description)).unwrap();
            embed_resource::compile_for(
                &rc,
                [bin],
                embed_resource::ParamsIncludeDirs([root.as_os_str()]),
            )
            .manifest_required()
            .expect("Failed to embed the icon, manifest and version information");
        }
    }
}

/// The version resource of a program: the release's version (`MOTION_CSR_VERSION`; 0.0.0 for a
/// development build), its name and who makes it.
fn version_info(file: &str, description: &str) -> String {
    let version = std::env::var("MOTION_CSR_VERSION")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "0.0.0-dev".into());
    let numbers: Vec<String> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|n| n.parse::<u16>().ok())
        .chain([0; 4])
        .take(4)
        .map(|n| n.to_string())
        .collect();
    let numbers = numbers.join(",");
    let version: String = version
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || ".-+".contains(*c))
        .collect();
    format!(
        r#"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
{{
  BLOCK "StringFileInfo"
  {{
    BLOCK "040904b0"
    {{
      VALUE "CompanyName", "Nitro4CSR"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{version}"
      VALUE "InternalName", "{description}"
      VALUE "OriginalFilename", "{file}"
      VALUE "ProductName", "Motion CSR"
      VALUE "ProductVersion", "{version}"
      VALUE "Comments", "https://github.com/Nitro4CSR/MotionCSR"
    }}
  }}
  BLOCK "VarFileInfo"
  {{
    VALUE "Translation", 0x409, 1200
  }}
}}
"#
    )
}

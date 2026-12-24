//! Locate the application's data folder independently of the process working directory.
//!
//! The application keeps what it downloads and generates (game data, result cache, history,
//! settings) in `.motion_csr` in the user's application data folder: `%APPDATA%\.motion_csr` on
//! Windows, `~/.motion_csr` on Linux and macOS.  Development builds (binaries under
//! `engine/target` of a source checkout) use the checkout instead, so tests and tools work on its
//! `data/`.  `--workdir` (launcher) or explicit paths (optimizer) override both.
use std::path::{Path, PathBuf};

/// Name of the data folder inside the user's application data folder.
pub const APP_FOLDER: &str = ".motion_csr";

/// The source checkout a development binary in `start` was built in.
fn development_checkout(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|p| {
            p.join("engine/Cargo.toml").is_file() && start.starts_with(p.join("engine/target"))
        })
        .map(Path::to_path_buf)
}

/// `%APPDATA%\.motion_csr` (Windows) or `~/.motion_csr` (elsewhere).
pub fn user_data_dir() -> Result<PathBuf, String> {
    let (var, hint) = if cfg!(windows) {
        ("APPDATA", "%APPDATA%")
    } else {
        ("HOME", "$HOME")
    };
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(|v| PathBuf::from(v).join(APP_FOLDER))
        .ok_or_else(|| {
            format!("{hint} is not set: start with --workdir DIR to choose the data folder")
        })
}

/// The data folder: the checkout for development builds, else [`user_data_dir`].
pub fn discover() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot locate the application: {e}"))?;
    match exe.parent().and_then(development_checkout) {
        Some(checkout) => Ok(checkout),
        None => user_data_dir(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_uses_the_user_data_folder_development_builds_the_checkout() {
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        // a release (anywhere outside engine/target, even inside a checkout) has no checkout
        assert_eq!(super::development_checkout(checkout), None);
        assert_eq!(
            super::development_checkout(&checkout.join("release-copy")),
            None
        );
        assert_eq!(
            super::development_checkout(&checkout.join("engine/target/release")).as_deref(),
            Some(checkout)
        );
        assert_eq!(
            super::development_checkout(&checkout.join("engine/target/debug/deps")).as_deref(),
            Some(checkout)
        );
        let dir = super::user_data_dir().unwrap();
        assert!(dir.ends_with(super::APP_FOLDER));
        let parent = if cfg!(windows) { "APPDATA" } else { "HOME" };
        assert_eq!(dir.parent().unwrap(), std::env::var_os(parent).unwrap());
    }

    #[test]
    fn clean_checkout_has_complete_runtime_data() {
        let root = super::discover().expect("test executable must locate its checkout data");
        let out = root.join("data/out");
        let meta = root.join("data/metadata");
        // the public repository holds no game data
        if !out.join("index.json").exists() {
            eprintln!("skipped: no game data in this checkout");
            return;
        }
        // every car of the data selection: index.json plus the cars only the fallback stage has
        let expected =
            crate::car_fallback::effective_index(&out, crate::metadata::data_mode(&meta))
                .unwrap()
                .len();
        let (loaded, failures) =
            crate::game_assets::validate(&out, &meta).expect("complete native data repository");
        assert!(
            failures.is_empty(),
            "cars missing required runtime data: {failures:?}"
        );
        assert_eq!(loaded, expected);
        let names: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("data/assets/car_names.json")).unwrap(),
        )
        .unwrap();
        assert!(names.is_object());
    }
}

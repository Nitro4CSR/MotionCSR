# Releases

Motion CSR is distributed through the repository's [GitHub releases](https://github.com/Nitro4CSR/MotionCSR/releases)
(2026-12-20). GitHub Actions builds them; the program's update check reads them
([USAGE.md](USAGE.md#updates)).

| | Stable release | Nightly build |
|---|---|---|
| Workflow | `.github/workflows/release.yml` | `.github/workflows/nightly.yml` |
| Started | by hand: **Actions → Release → Run workflow** | by every push to `main` |
| Version | the one you enter: `X.Y.Z` | automatic: `X.Y.Z-nightly.N` |
| Published as | release, marked **Latest** | pre-release (the newest 10 are kept) |
| Offered to | Stable and Nightly channels | Nightly channel |

Both build every platform with `package.yml`, with the version stamped in (the launcher's
`MOTION_CSR_VERSION`, the Android app's version name and code). The files are named as the update
check expects them; keep the names:

| File | Contents |
|---|---|
| `MotionCSR-windows-x64.zip` | `MotionCSR.exe`, `optimize.exe` (Intel/AMD 64-bit) |
| `MotionCSR-windows-arm64.zip` | the same for ARM64 Windows (Snapdragon and other ARM PCs) |
| `MotionCSR-linux-x64.tar.gz` | `MotionCSR`, `optimize` (x86_64, glibc 2.17+) |
| `MotionCSR-linux-arm64.tar.gz` | the same for ARM64 Linux (aarch64, glibc 2.17+: Raspberry Pi 4/5 with a 64-bit system, ARM servers) |
| `MotionCSR-macos.zip` | `MotionCSR-macos`, `optimize-macos` (one universal file each: Intel and Apple Silicon), `Motion CSR.app` |
| `MotionCSR-android-arm64.apk` | the Android app for phones and ARM tablets (Android 10+) |
| `MotionCSR-android-x86_64.apk` | the same for emulators and x86 Chromebooks |
| `SHA256SUMS.txt` | SHA-256 of the seven files; the update check installs a download only if it matches |

No release contains game data: every installation downloads it on its first start. Every build
computes the same results: the simulation is exact on x86-64 and ARM64 (NEON)
alike, so the result cache and the online cache are shared across all of them. Each program looks
for its own system's and architecture's file when it updates itself.

## Version numbers

- A **release** is `X.Y.Z`. You choose it; it must be newer than the last release (`1.0.0`, then
  e.g. `1.0.1` for fixes, `1.1.0` for new features, `2.0.0` for big changes). At most 199.99.99
  (the Android version code).
- A **nightly** is the next patch version and the number of commits since the last release:
  release `1.2.3` plus 5 commits gives `1.2.4-nightly.5`. Before the first release it counts from
  `0.0.0` (`0.0.1-nightly.N`). A push whose commit is a release already makes no nightly.
- Order: `1.2.3` < `1.2.4-nightly.5` < `1.2.4` (also `1.3.0`). Every release installs over the
  nightlies before it, on Android too.

`tools/release/version.sh` computes and checks them (`nightly`, `release X.Y.Z`, `last`).

## One-time set-up

1. **Android signing key.** An APK only installs over the installed app if both are signed with
   the same key, so the releases use the key of your Android builds, `android\debug.keystore`
   (password `android`). Add it as a repository secret (**Settings → Secrets and variables →
   Actions → New repository secret**):
   - name `ANDROID_KEYSTORE_BASE64`, value: the file as base64. In PowerShell:
     ```powershell
     [Convert]::ToBase64String([IO.File]::ReadAllBytes("android\debug.keystore")) | Set-Clipboard
     ```
     then paste it as the value.
   - only for a key with another password: `ANDROID_KEYSTORE_PASSWORD`.

   Without the secret the Android build stops with an error instead of signing with a new key.
   Keep `android\debug.keystore` safe (it is not in Git): a lost key means every user has to
   uninstall the app, which deletes its data.
2. **Workflow permissions.** The workflows ask for the permissions they need (`contents: write`
   only in the publishing job); nothing to change unless the organisation restricts Actions.
3. **Default branch** `main`: the nightly workflow runs on pushes to it.

## Microsoft Defender and Windows

The Windows programs are not signed. Defender's machine learning has several times taken the
launcher for `Trojan:Win32/Bearfoos.A!ml` / `.B!ml` (14 detections from 2026-11-12 to 2026-12-24, never
the optimizer): an unknown, unsigned program is judged by what it looks like. So:

- **No hidden or encoded command lines.** Until 2026-12-24 the launcher added its firewall rule with
  hidden PowerShell, Base64-encoded commands and a second, elevated one, which is what malware
  droppers do. It now calls Windows directly and runs `netsh` in plain text. Keep it that way: no
  `-EncodedCommand`, no hidden shells, no `cmd /C`.
- **Say what the program is.** `build.rs` gives both programs a version resource (name, version,
  maker), and the launcher's manifest states that it never asks for administrator rights itself.
- **Sign releases.** A code-signing certificate is the lasting answer: its reputation carries over from
  release to release. A self-signed certificate does not help.
- **Report a false positive** with the exact file at https://www.microsoft.com/wdsi/filesubmission
  (as software developer). Do not change files just to get past a scan.

## Publishing the source

The public repository is a copy of the development folder without the game's own material (2026-12-24):

```
python tools/release/publish_source.py "# codebase" MotionCSR/github_repo
```

It leaves out `data/`, `research/`, `tools/re/`, `TRACK_CONDITIONS.md` and `LAUNCH_INPUTS.md`, turns this
folder's `README.md` into `DEVELOPMENT.md` (the public README, `docs/` and `.github/` are the
repository's own), and stops when a file holds something private. Workflow files it names have to be
copied by hand. Then review `git diff` and commit. A push to `main` starts a nightly build; put
`[skip ci]` in the commit message to prevent that.

## Making a release

1. Make sure `main` builds (the **Rust build** workflow is green).
2. **Actions → Release → Run workflow**, branch `main`, enter the version (e.g. `1.0.0`), **Run**.
3. About 20–30 minutes later the release `v1.0.0` exists with its files, the commits
   since the previous release and a download table (`tools/release/notes.sh`). Motion CSR
   installations on either channel offer it within 6 hours or at their next start.

If the version is invalid or not newer than the last release, the first job stops and nothing is
built. If a build fails, nothing is published and no tag is made; fix it and run the workflow
again with the same version.

## Nightly builds

Nothing to do: every push to `main` builds and publishes one (about 20–30 minutes). Pushes that
arrive while one is building wait; of several waiting pushes only the newest is built. Its
description is the download table (`tools/release/notes.sh`). The newest 10 nightlies are kept; older ones and their
tags are deleted.

To withdraw a broken nightly or release, delete it on GitHub (and its tag): the update check only
sees the releases that exist.

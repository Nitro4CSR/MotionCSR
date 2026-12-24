//! One-time, explicitly selected local-subnet access across all network types. Never deletes or repairs an installed rule.
//! Windows: a port rule (Windows Defender Firewall); Linux: UFW rules per local subnet; macOS: the
//! launcher allowed in the Application Firewall (per program, no ports).
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::process::Command;

pub const RULE_NAME: &str = "MotionCSR-Webview";

/// Whether the launcher's Network setting needs a firewall rule on this platform (2026-11-19).
/// Android has no host firewall for incoming connections to an app: the phone's web UI is reachable
/// from the local network as it is, so nothing is set up and no firewall warning is shown there.
pub const fn needed() -> bool {
    !cfg!(target_os = "android")
}

/// What `setup_once` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setup {
    /// Nothing to do: local mode, or the rule was set up before.
    Skipped,
    /// A rule for the port was already in place; none was added.
    Found,
    /// The rule was added (and, where the firewall can be read, confirmed).
    Created,
}

/// Sets up the rule once.  `exists`: whether an enabled inbound allow rule of the launcher covers
/// the port (`None`: the firewall cannot be read without elevation).  A rule already in place is
/// only recorded; after `create`, `added` is set only when the rule is confirmed (or cannot be
/// read, and the firewall tool reported success) (2026-11-27).
pub fn setup_once(
    network: bool,
    added: &mut bool,
    port: u16,
    exists: impl Fn(u16) -> Option<bool>,
    create: impl FnOnce(u16) -> Result<(), String>,
) -> Result<Setup, String> {
    if !network || *added {
        return Ok(Setup::Skipped);
    }
    if port == 0 {
        return Err("Firewall setup requires a nonzero configured port".into());
    }
    if exists(port) == Some(true) {
        *added = true;
        return Ok(Setup::Found);
    }
    create(port)?;
    if exists(port) == Some(false) {
        return Err(format!(
            "The firewall rule for TCP port {port} is not in place after setup; no success flag was saved"
        ));
    }
    *added = true;
    Ok(Setup::Created)
}

/// Whether a rule as Windows stores it (`v2.31|Action=Allow|Active=TRUE|Dir=In|Protocol=6|
/// LPort=4444|RA4=LocalSubnet|Name=MotionCSR-Webview|`, [MS-GPFAS] 2.2.2.19) is an enabled inbound
/// allow rule of the launcher (by its display name, earlier versions' rules included) for the port.
#[cfg(any(windows, test))]
fn windows_rule_covers(rule: &str, port: u16) -> bool {
    let has = |key: &str, value: &str| {
        rule.split('|')
            .filter_map(|f| f.split_once('='))
            .any(|(k, v)| k.eq_ignore_ascii_case(key) && v.eq_ignore_ascii_case(value))
    };
    has("Name", RULE_NAME)
        && has("Action", "Allow")
        && has("Active", "TRUE")
        && has("Dir", "In")
        && has("LPort", &port.to_string())
}

/// `netsh`'s arguments that add the launcher's rule: inbound TCP on this port, from the local subnet
/// only, on every network type.
#[cfg(any(windows, test))]
fn windows_rule_args(port: u16) -> String {
    format!(
        "advfirewall firewall add rule name=\"{RULE_NAME}\" dir=in action=allow protocol=TCP localport={port} profile=any remoteip=localsubnet enable=yes"
    )
}

/// Windows (2026-12-24: plain system calls; before, PowerShell with encoded commands).
#[cfg(windows)]
mod windows_api {
    use std::ffi::c_void;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            key: isize,
            sub: *const u16,
            options: u32,
            sam: u32,
            out: *mut isize,
        ) -> i32;
        fn RegEnumValueW(
            key: isize,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    #[repr(C)]
    struct ShellExecuteInfoW {
        size: u32,
        mask: u32,
        hwnd: *mut c_void,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        directory: *const u16,
        show: i32,
        instance: *mut c_void,
        id_list: *mut c_void,
        class: *const u16,
        class_key: *mut c_void,
        hot_key: u32,
        icon: *mut c_void,
        process: *mut c_void,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
    }

    unsafe extern "system" {
        fn WaitForSingleObject(handle: *mut c_void, ms: u32) -> u32;
        fn GetExitCodeProcess(process: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The stored rules of Windows Defender Firewall; reading them needs no elevation.  None: not
    /// readable.
    pub fn firewall_rules() -> Option<Vec<String>> {
        const LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
        const KEY_READ: u32 = 0x2_0019;
        const NO_MORE_ITEMS: i32 = 259;
        const MORE_DATA: i32 = 234;
        let path = wide(
            r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules",
        );
        let mut key = 0isize;
        // SAFETY: documented registry calls with buffers of the lengths given; the key is closed.
        unsafe {
            if RegOpenKeyExW(LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut key) != 0 {
                return None;
            }
            let mut rules = Vec::new();
            let mut name = vec![0u16; 16384];
            let mut data = vec![0u8; 65536];
            let mut index = 0;
            let read = loop {
                let (mut n, mut d) = (name.len() as u32, data.len() as u32);
                let none = std::ptr::null_mut();
                match RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut n,
                    none,
                    none,
                    data.as_mut_ptr(),
                    &mut d,
                ) {
                    0 => {
                        let text: Vec<u16> = data[..d as usize]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                            .take_while(|&c| c != 0)
                            .collect();
                        rules.push(String::from_utf16_lossy(&text));
                    }
                    MORE_DATA => {} // no rule of ours is that long
                    NO_MORE_ITEMS => break true,
                    _ => break false,
                }
                index += 1;
            };
            RegCloseKey(key);
            read.then_some(rules)
        }
    }

    /// Run a program as administrator (Windows asks the user) and wait for it: its exit code.
    pub fn run_elevated(file: &str, parameters: &str) -> Result<u32, String> {
        const NO_CLOSE_PROCESS: u32 = 0x40;
        const MINIMIZED: i32 = 7;
        const INFINITE: u32 = u32::MAX;
        let (verb, file, parameters) = (wide("runas"), wide(file), wide(parameters));
        // SAFETY: the documented structure (its size in `size`); the strings outlive the call; the
        // process handle is closed.
        unsafe {
            let mut info: ShellExecuteInfoW = std::mem::zeroed();
            info.size = std::mem::size_of::<ShellExecuteInfoW>() as u32;
            info.mask = NO_CLOSE_PROCESS;
            info.verb = verb.as_ptr();
            info.file = file.as_ptr();
            info.parameters = parameters.as_ptr();
            info.show = MINIMIZED;
            if ShellExecuteExW(&mut info) == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            if info.process.is_null() {
                return Err("no process was started".into());
            }
            WaitForSingleObject(info.process, INFINITE);
            let mut code = 1;
            GetExitCodeProcess(info.process, &mut code);
            CloseHandle(info.process);
            Ok(code)
        }
    }
}

#[cfg(windows)]
pub fn exists(port: u16) -> Option<bool> {
    windows_api::firewall_rules().map(|rules| rules.iter().any(|r| windows_rule_covers(r, port)))
}

/// UFW's rules can only be read as root: not inspected (its `allow` skips a rule that exists).
#[cfg(not(any(windows, target_os = "macos")))]
pub fn exists(_port: u16) -> Option<bool> {
    None
}

/// Adds the rule with Windows' own `netsh`, as administrator: the prompt shows that program and what
/// it is asked to do, nothing else runs elevated.
#[cfg(windows)]
pub fn create(port: u16) -> Result<(), String> {
    let system = std::env::var("SystemRoot").map_err(|_| "SystemRoot is unavailable")?;
    let declined = |why: String| {
        format!("Firewall setup was declined or failed. Network access may remain blocked. {why}")
    };
    match windows_api::run_elevated(
        &format!(r"{system}\System32\netsh.exe"),
        &windows_rule_args(port),
    ) {
        Ok(0) => Ok(()),
        Ok(code) => Err(declined(format!("(netsh exit code {code})"))),
        Err(e) => Err(declined(e)),
    }
}

#[cfg(any(target_os = "linux", test))]
fn local_subnet(address: &str, prefix: u32) -> Option<String> {
    let ip: std::net::Ipv4Addr = address.parse().ok()?;
    if !(1..=32).contains(&prefix) {
        return None;
    }
    let mask = u32::MAX << (32 - prefix);
    Some(format!(
        "{}/{prefix}",
        std::net::Ipv4Addr::from(u32::from(ip) & mask)
    ))
}

#[cfg(any(target_os = "linux", test))]
fn active_local_subnets(addresses: &serde_json::Value) -> Result<Vec<(String, String)>, String> {
    let mut selected = Vec::new();
    for interface in addresses.as_array().ok_or("Invalid interface response")? {
        let Some(dev) = interface["ifname"].as_str() else {
            continue;
        };
        if dev == "lo" {
            continue;
        }
        let flags = interface["flags"].as_array();
        if !flags.is_some_and(|f| f.iter().any(|x| x == "UP")) {
            continue;
        }
        for addr in interface["addr_info"].as_array().into_iter().flatten() {
            if addr["family"] != "inet" {
                continue;
            }
            if let (Some(ip), Some(prefix)) = (addr["local"].as_str(), addr["prefixlen"].as_u64())
                && let Ok(prefix) = u32::try_from(prefix)
                && let Some(subnet) = local_subnet(ip, prefix)
            {
                let target = (dev.to_string(), subnet);
                if !selected.contains(&target) {
                    selected.push(target);
                }
            }
        }
    }
    if selected.is_empty() {
        Err("No active IPv4 network interface was found; no firewall rule was added".into())
    } else {
        Ok(selected)
    }
}

#[cfg(any(target_os = "linux", test))]
fn ufw_args(port: u16, dev: &str, subnet: &str) -> Vec<String> {
    [
        "allow",
        "in",
        "on",
        dev,
        "proto",
        "tcp",
        "from",
        subnet,
        "to",
        "any",
        "port",
        &port.to_string(),
        "comment",
        RULE_NAME,
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

#[cfg(target_os = "linux")]
fn executable(name: &str) -> Option<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    // Use system-managed commands, not a project-local program with the same name.
    ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]
        .iter()
        .map(|d| std::path::Path::new(d).join(name))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(target_os = "linux")]
pub fn create(port: u16) -> Result<(), String> {
    let ufw = executable("ufw").ok_or("UFW is not installed; configure your firewall manually")?;
    let ip = executable("ip").ok_or("The ip utility is required to detect local subnets")?;
    let out = Command::new(&ip)
        .args(["-j", "-4", "address", "show"])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into());
    }
    let addresses: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| e.to_string())?;
    let subnets = active_local_subnets(&addresses)?;
    let pkexec = executable("pkexec");
    let sudo = if pkexec.is_none() {
        Some(executable("sudo").ok_or("Neither pkexec nor sudo is installed")?)
    } else {
        None
    };
    for (dev, subnet) in subnets {
        let mut command = if let Some(pkexec) = &pkexec {
            Command::new(pkexec)
        } else {
            let mut c = Command::new(sudo.as_ref().expect("sudo path checked above"));
            c.arg("--");
            c
        };
        // Pass arguments directly, with no elevated shell. sudo can use the launcher's terminal.
        let status = command
            .arg(&ufw)
            .args(ufw_args(port, &dev, &subnet))
            .status()
            .map_err(|e| e.to_string())?;
        if !status.success() {
            return Err("Firewall setup was declined or failed; no success flag was saved".into());
        }
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn create(_port: u16) -> Result<(), String> {
    Err(
        "Automatic firewall setup supports Windows, macOS and Linux/UFW; configure this platform manually"
            .into(),
    )
}

// ---- macOS: the Application Firewall (2026-12-01) ----
//
// The macOS firewall has no port rules: it allows or blocks incoming connections per program
// (identified by its path and code signature).  The rule is therefore "the launcher may accept
// incoming connections", added with `socketfilterfw --add` + `--unblockapp` as administrator
// (the system password dialog, through osascript).  Reading the state needs no administrator.
// `port` is not used.  Managed Macs (a configuration profile) refuse command-line changes.

#[cfg(any(target_os = "macos", test))]
const SOCKETFILTERFW: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";

/// `--getglobalstate`: "Firewall is enabled. (State = 1)" / "Firewall is disabled. (State = 0)";
/// state 2 is "block all incoming connections".  `None`: not understood.
#[cfg(any(target_os = "macos", test))]
fn macos_firewall_on(out: &str) -> Option<bool> {
    if let Some(i) = out.find("State = ") {
        return match out[i + 8..].chars().next()? {
            '0' => Some(false),
            '1' | '2' => Some(true),
            _ => None,
        };
    }
    let l = out.to_ascii_lowercase();
    if l.contains("disabled") {
        Some(false)
    } else if l.contains("enabled") {
        Some(true)
    } else {
        None
    }
}

/// `--getblockall`: "Block all DISABLED!" / "Block all ENABLED!" (state 2 of `--getglobalstate`
/// says the same).
#[cfg(any(target_os = "macos", test))]
fn macos_block_all(blockall: &str, global: &str) -> bool {
    global.contains("State = 2") || {
        let l = blockall.to_ascii_lowercase();
        l.contains("enabled") && !l.contains("disabled")
    }
}

/// `--getappblocked PATH`: "... is permitted" / "... is blocked"; anything else (a program the
/// firewall does not list, a changed wording) is unknown.
#[cfg(any(target_os = "macos", test))]
fn macos_app_permitted(out: &str) -> Option<bool> {
    if out.contains("is permitted") {
        Some(true)
    } else if out.contains("is blocked") {
        Some(false)
    } else {
        None
    }
}

/// The administrator step: osascript runs one fixed shell command with the program's path as an
/// argument (`quoted form of`, never spliced into the script text).
#[cfg(any(target_os = "macos", test))]
fn macos_allow_args(program: &str) -> Vec<String> {
    let script = [
        "on run argv",
        &format!("set fw to quoted form of \"{SOCKETFILTERFW}\""),
        "set target_path to quoted form of (item 1 of argv)",
        "do shell script fw & \" --add \" & target_path & \" && \" & fw & \" --unblockapp \" & target_path \
         with prompt \"Motion CSR asks to let devices on your network open its web page \
         (macOS firewall: allow incoming connections for Motion CSR).\" with administrator privileges",
        "end run",
    ];
    let mut args = Vec::new();
    for line in script {
        args.push("-e".to_string());
        args.push(line.to_string());
    }
    args.push(program.to_string());
    args
}

#[cfg(target_os = "macos")]
fn socketfilterfw(args: &[&std::ffi::OsStr]) -> Option<String> {
    let out = Command::new(SOCKETFILTERFW).args(args).output().ok()?;
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    Some(s)
}

#[cfg(target_os = "macos")]
fn macos_state() -> Option<(bool, bool)> {
    let global = socketfilterfw(&["--getglobalstate".as_ref()])?;
    let on = macos_firewall_on(&global)?;
    let blockall = socketfilterfw(&["--getblockall".as_ref()]).unwrap_or_default();
    Some((on, on && macos_block_all(&blockall, &global)))
}

/// Firewall off: nothing blocks incoming connections (`Some(true)`).  On: whether the launcher is
/// permitted; "block all incoming connections" blocks it whatever its entry says.
#[cfg(target_os = "macos")]
pub fn exists(_port: u16) -> Option<bool> {
    let (on, block_all) = macos_state()?;
    if !on {
        return Some(true);
    }
    if block_all {
        return Some(false);
    }
    let exe = std::env::current_exe().ok()?;
    macos_app_permitted(&socketfilterfw(&[
        "--getappblocked".as_ref(),
        exe.as_os_str(),
    ])?)
}

#[cfg(target_os = "macos")]
pub fn create(_port: u16) -> Result<(), String> {
    if let Some((true, true)) = macos_state() {
        return Err(
            "The macOS firewall blocks all incoming connections (System Settings → \
                    Network → Firewall → Options); turn that off to use network access"
                .into(),
        );
    }
    let exe = std::env::current_exe().map_err(|e| format!("Cannot locate the launcher: {e}"))?;
    let out = Command::new("/usr/bin/osascript")
        .args(macos_allow_args(&exe.to_string_lossy()))
        .output()
        .map_err(|e| format!("Cannot request firewall access: {e}"))?;
    let text = format!(
        "{} {}",
        String::from_utf8_lossy(&out.stdout).trim(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    if !out.status.success() {
        return Err(format!(
            "Firewall setup was declined or failed. Network access may remain blocked. {}",
            text.trim()
        ));
    }
    if text.contains("cannot be modified") {
        return Err(format!(
            "This Mac's firewall is managed (configuration profile): {}",
            text.trim()
        ));
    }
    Ok(())
}

/// Log lines of the launcher for a rule that was found or added.
pub fn describe(done: Setup) -> &'static str {
    match (cfg!(target_os = "macos"), done) {
        (true, Setup::Found) => {
            "the macOS firewall already lets Motion CSR accept connections (or is off)"
        }
        (true, _) => {
            "Motion CSR was allowed in the macOS firewall; the entry will be left in place"
        }
        (false, Setup::Found) => {
            "MotionCSR-Webview firewall rule for this port is already in place"
        }
        (false, _) => "MotionCSR-Webview firewall rule created; it will be left in place",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn local_failed_and_previously_added_never_mark_or_recreate() {
        let mut added = false;
        let none = |_| None;
        assert_eq!(
            setup_once(false, &mut added, 5555, none, |_| panic!(
                "Local mode modified firewall"
            ))
            .unwrap(),
            Setup::Skipped
        );
        assert!(setup_once(true, &mut added, 5555, none, |_| Err("declined".into())).is_err());
        assert!(!added);
        assert_eq!(
            setup_once(true, &mut added, 5555, none, |p| {
                assert_eq!(p, 5555);
                Ok(())
            })
            .unwrap(),
            Setup::Created
        );
        assert!(added);
        // No inspection/recreation even after manual deletion or a configured-port change.
        let found = |_| panic!("inspected again");
        assert_eq!(
            setup_once(true, &mut added, 6666, found, |_| panic!("recreated rule")).unwrap(),
            Setup::Skipped
        );
        assert_eq!(
            setup_once(false, &mut added, 6666, found, |_| panic!("removed rule")).unwrap(),
            Setup::Skipped
        );
    }
    #[test]
    fn rule_in_place_is_recorded_without_adding_and_unconfirmed_rule_is_not() {
        let mut added = false;
        assert_eq!(
            setup_once(
                true,
                &mut added,
                5555,
                |_| Some(true),
                |_| panic!("added twice")
            )
            .unwrap(),
            Setup::Found
        );
        assert!(added);
        // the tool reported success, but the rule is not there: no flag
        let mut added = false;
        assert!(setup_once(true, &mut added, 5555, |_| Some(false), |_| Ok(())).is_err());
        assert!(!added);
        // confirmed after adding
        let mut added = false;
        let seen = std::cell::Cell::new(false);
        let exists = |_| Some(seen.get());
        assert_eq!(
            setup_once(true, &mut added, 5555, exists, |_| {
                seen.set(true);
                Ok(())
            })
            .unwrap(),
            Setup::Created
        );
        assert!(added);
    }
    #[test]
    fn windows_payload_covers_all_profiles_and_limits_source_direction_and_port() {
        let args = windows_rule_args(54321);
        for expected in [
            "add rule name=\"MotionCSR-Webview\"",
            "dir=in",
            "action=allow",
            "protocol=TCP",
            "localport=54321",
            "profile=any",
            "remoteip=localsubnet",
        ] {
            assert!(args.contains(expected));
        }
        assert!(!args.contains("4444"));
        // as Windows stores this rule, and the one earlier versions made with PowerShell
        let netsh = "v2.31|Action=Allow|Active=TRUE|Dir=In|Protocol=6|LPort=54321|RA4=LocalSubnet|RA6=LocalSubnet|Name=MotionCSR-Webview|";
        let earlier = "v2.31|Action=Allow|Active=TRUE|Dir=In|Protocol=6|LPort=54321|RA42=LocalSubnet|Name=MotionCSR-Webview|";
        assert!(windows_rule_covers(netsh, 54321));
        assert!(windows_rule_covers(earlier, 54321));
        assert!(!windows_rule_covers(netsh, 5432));
        for (from, to) in [
            ("Action=Allow", "Action=Block"),
            ("Active=TRUE", "Active=FALSE"),
            ("Dir=In", "Dir=Out"),
            ("Name=MotionCSR-Webview", "Name=Other"),
        ] {
            assert!(!windows_rule_covers(&netsh.replace(from, to), 54321));
        }
    }
    /// The rules of this computer can be read, without elevation.
    #[cfg(windows)]
    #[test]
    fn windows_firewall_rules_are_readable() {
        let rules = windows_api::firewall_rules().expect("firewall rules");
        assert!(rules.iter().any(|r| r.contains("Action=Allow")));
        println!(
            "{} rules, {} of the launcher",
            rules.len(),
            rules
                .iter()
                .filter(|r| r.contains("Name=MotionCSR-Webview|"))
                .count()
        );
    }
    #[test]
    fn macos_firewall_outputs_and_allow_command() {
        assert_eq!(
            macos_firewall_on("Firewall is disabled. (State = 0)"),
            Some(false)
        );
        assert_eq!(
            macos_firewall_on("Firewall is enabled. (State = 1)"),
            Some(true)
        );
        assert_eq!(
            macos_firewall_on(
                "Firewall is blocking all non-essential incoming connections. (State = 2)"
            ),
            Some(true)
        );
        assert_eq!(macos_firewall_on("Firewall is enabled."), Some(true));
        assert_eq!(macos_firewall_on("socketfilterfw: unknown"), None);
        assert!(!macos_block_all(
            "Block all DISABLED! ",
            "Firewall is enabled. (State = 1)"
        ));
        assert!(macos_block_all(
            "Block all ENABLED! ",
            "Firewall is enabled. (State = 1)"
        ));
        assert!(macos_block_all("", "(State = 2)"));
        assert_eq!(
            macos_app_permitted("Incoming connection to the application is permitted"),
            Some(true)
        );
        assert_eq!(
            macos_app_permitted(
                "Incoming connection to /Users/x/Motion CSR/MotionCSR-macos is blocked"
            ),
            Some(false)
        );
        assert_eq!(
            macos_app_permitted("The application is not part of the firewall"),
            None
        );
        // the path is the last argument, never inside the script; the script is fixed
        let path = "/Users/x/it's \"odd\" & rm -rf ~/MotionCSR-macos";
        let args = macos_allow_args(path);
        assert_eq!(args.last().unwrap(), path);
        assert!(args[..args.len() - 1].iter().all(|a| !a.contains("odd")));
        assert_eq!(
            args[..args.len() - 1].iter().filter(|a| *a == "-e").count(),
            5
        );
        let script = args.join("\n");
        assert!(script.contains("quoted form of (item 1 of argv)"));
        assert!(script.contains("--add"));
        assert!(script.contains("--unblockapp"));
        assert!(script.contains("with administrator privileges"));
        assert!(describe(Setup::Created).contains("left in place"));
    }
    #[test]
    fn linux_covers_all_active_network_types_but_only_local_subnets() {
        let addresses = json!([
            {"ifname":"lo","flags":["UP","LOOPBACK"],"addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
            {"ifname":"tun0","flags":["UP","POINTOPOINT"],"addr_info":[{"family":"inet","local":"10.0.0.1","prefixlen":24}]},
            {"ifname":"eth0","flags":["UP"],"addr_info":[{"family":"inet","local":"203.0.113.42","prefixlen":24}]},
            {"ifname":"wlan0","flags":["UP"],"addr_info":[{"family":"inet","local":"192.168.50.123","prefixlen":24}]},
            {"ifname":"down0","flags":[],"addr_info":[{"family":"inet","local":"172.16.0.5","prefixlen":16}]}
        ]);
        let subnets = active_local_subnets(&addresses).unwrap();
        assert_eq!(
            subnets,
            vec![
                ("tun0".into(), "10.0.0.0/24".into()),
                ("eth0".into(), "203.0.113.0/24".into()),
                ("wlan0".into(), "192.168.50.0/24".into()),
            ]
        );
        let args = ufw_args(5555, "eth0", "203.0.113.0/24");
        assert_eq!(
            args,
            [
                "allow",
                "in",
                "on",
                "eth0",
                "proto",
                "tcp",
                "from",
                "203.0.113.0/24",
                "to",
                "any",
                "port",
                "5555",
                "comment",
                RULE_NAME
            ]
        );
        assert_eq!(local_subnet("192.168.1.1", 0), None);
        assert_eq!(local_subnet("192.168.1.1", 33), None);
        assert_eq!(local_subnet("8.8.8.8", 24), Some("8.8.8.0/24".into()));
        assert!(active_local_subnets(&json!([])).is_err());
    }
}

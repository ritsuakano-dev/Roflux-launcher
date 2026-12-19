use crate::store::Account;
use serde::Deserialize;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

#[derive(Deserialize)]
struct AuthUser {
    id: u64,
    name: String,
    #[serde(rename = "displayName")]
    display_name: String,
}

/// One shared client (connection pool + TLS sessions are reused instead of rebuilt per call).
fn client() -> reqwest::blocking::Client {
    static C: std::sync::OnceLock<reqwest::blocking::Client> = std::sync::OnceLock::new();
    C.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(UA)
            .timeout(std::time::Duration::from_secs(15))
            .build()
            .expect("http client")
    })
    .clone()
}

fn clean_cookie(raw: &str) -> String {
    let c = raw.trim().trim_matches('"');
    c.strip_prefix(".ROBLOSECURITY=").unwrap_or(c).trim().trim_end_matches(';').to_string()
}

fn cookie_header(cookie: &str) -> String {
    format!(".ROBLOSECURITY={cookie}")
}

pub fn authenticated_user(cookie: &str) -> Result<(u64, String, String), String> {
    let resp = client()
        .get("https://users.roblox.com/v1/users/authenticated")
        .header("Cookie", cookie_header(cookie))
        .send()
        .map_err(|e| format!("Network error: {e}"))?;
    if resp.status().as_u16() == 401 {
        return Err("Session expired (401) — cookie is invalid".into());
    }
    if !resp.status().is_success() {
        return Err(format!("Roblox returned {}", resp.status()));
    }
    let u: AuthUser = resp.json().map_err(|e| format!("Bad response: {e}"))?;
    Ok((u.id, u.name, u.display_name))
}

fn fetch_avatar(id: u64) -> Option<Vec<u8>> {
    let c = client();
    let v: serde_json::Value = c
        .get(format!(
            "https://thumbnails.roblox.com/v1/users/avatar-headshot?userIds={id}&size=150x150&format=Png&isCircular=false"
        ))
        .send()
        .ok()?
        .json()
        .ok()?;
    let url = v["data"][0]["imageUrl"].as_str()?;
    Some(c.get(url).send().ok()?.bytes().ok()?.to_vec())
}

/// Validates a cookie and builds an `Account` plus its avatar PNG.
pub fn add_account(raw: &str) -> Result<(Account, Option<Vec<u8>>), String> {
    let cookie = clean_cookie(raw);
    if cookie.len() < 50 {
        return Err("That doesn't look like a .ROBLOSECURITY cookie".into());
    }
    let (id, name, display) = authenticated_user(&cookie)?;
    let avatar = fetch_avatar(id);
    let acc = Account::new(id, name, display, &cookie).ok_or("Could not encrypt cookie")?;
    Ok((acc, avatar))
}

fn csrf_token(c: &reqwest::blocking::Client, cookie: &str) -> Result<String, String> {
    let r = c
        .post("https://auth.roblox.com/v2/logout")
        .header("Cookie", cookie_header(cookie))
        .header("Content-Length", "0")
        .send()
        .map_err(|e| format!("Network error: {e}"))?;
    r.headers()
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .ok_or_else(|| "Could not get CSRF token (cookie expired?)".into())
}

fn encode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

const NO_WINDOW: u32 = 0x0800_0000;

/// PIDs of running Roblox clients (process snapshot; no child process is spawned).
pub fn roblox_pids() -> std::collections::HashSet<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut out = std::collections::HashSet::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
        let mut pe = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut pe).is_ok();
        while ok {
            let len = pe.szExeFile.iter().position(|&c| c == 0).unwrap_or(pe.szExeFile.len());
            if String::from_utf16_lossy(&pe.szExeFile[..len]).eq_ignore_ascii_case("RobloxPlayerBeta.exe") {
                out.insert(pe.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut pe).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    out
}

pub fn kill(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(h, 1);
            let _ = CloseHandle(h);
        }
    }
}

/// Is this user currently in a game? (Presence type 2 = InGame.)
pub fn in_game(cookie: &str, user_id: u64) -> Result<bool, String> {
    let c = client();
    let csrf = csrf_token(&c, cookie)?;
    let r = c
        .post("https://presence.roblox.com/v1/presence/users")
        .header("Cookie", cookie_header(cookie))
        .header("X-CSRF-TOKEN", csrf)
        .json(&serde_json::json!({ "userIds": [user_id] }))
        .send()
        .map_err(|e| format!("Network error: {e}"))?;
    if r.status().as_u16() == 401 {
        return Err("Session expired (401)".into());
    }
    let v: serde_json::Value = r.json().map_err(|e| format!("Bad response: {e}"))?;
    let t = v["userPresences"][0]["userPresenceType"].as_i64().ok_or("No presence data")?;
    Ok(t == 2)
}

/// Whether this player build understands the `--app` launch flag (newer clients).
fn uses_app_flag(exe: &std::path::Path) -> bool {
    std::fs::read(exe).map(|b| b.windows(6).any(|w| w == b"--app\0")).unwrap_or(false)
}

static LAUNCH_LOCK: Mutex<()> = Mutex::new(());

/// Launches Roblox for this cookie into `place_id` (and a specific server if `job_id` is given).
/// Returns the PID of the new RobloxPlayerBeta.exe.
pub fn launch(cookie: &str, place_id: u64, job_id: Option<&str>) -> Result<u32, String> {
    let _guard = LAUNCH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let before = roblox_pids();
    let c = client();
    let csrf = csrf_token(&c, cookie)?;
    let r = c
        .post("https://auth.roblox.com/v1/authentication-ticket")
        .header("Cookie", cookie_header(cookie))
        .header("X-CSRF-TOKEN", csrf)
        .header("Referer", format!("https://www.roblox.com/games/{place_id}"))
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .map_err(|e| format!("Network error: {e}"))?;
    if r.status().as_u16() == 401 {
        return Err("Session expired (401) — re-add this account".into());
    }
    let ticket = r
        .headers()
        .get("rbx-authentication-ticket")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .ok_or_else(|| format!("No auth ticket returned ({})", r.status()))?;

    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_millis();
    let tracker = 100_000_000_000u128 + (now % 800_000_000_000);
    let launcher = match job_id.map(str::trim).filter(|j| !j.is_empty()) {
        Some(job) => format!(
            "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGameJob&browserTrackerId={tracker}&placeId={place_id}&gameId={job}&isPlayTogetherGame=false"
        ),
        None => format!(
            "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGame&browserTrackerId={tracker}&placeId={place_id}&isPlayTogetherGame=false"
        ),
    };
    let uri = format!(
        "roblox-player:1+launchmode:play+gameinfo:{ticket}+launchtime:{now}+placelauncherurl:{}+browsertrackerid:{tracker}+robloxLocale:en_us+gameLocale:en_us+channel:+LaunchExp:InApp",
        encode(&launcher)
    );
    if let Some(exe) = selected_exe() {
        // A specific version was chosen: run its player directly instead of the protocol handler
        // (which would always start the newest version).
        let launchtime = format!("--launchtime={now}");
        std::process::Command::new(&exe)
            .current_dir(exe.parent().unwrap_or(std::path::Path::new(".")))
            .args(if uses_app_flag(&exe) {
                // Current clients: same arguments the roblox-player: handler passes.
                vec![
                    "--app".to_string(), "-t".into(), ticket.clone(),
                    "-j".into(), launcher.clone(),
                    "-b".into(), tracker.to_string(),
                    launchtime, "--rloc".into(), "en_us".into(), "--gloc".into(), "en_us".into(),
                ]
            } else {
                // Older clients.
                vec![
                    "--play".to_string(), "-t".into(), ticket.clone(),
                    "-a".into(), "https://auth.roblox.com/v1/authentication-ticket/redeem".into(),
                    "-j".into(), launcher.clone(),
                    "-b".into(), tracker.to_string(),
                    launchtime, "--rloc".into(), "en_us".into(), "--gloc".into(), "en_us".into(),
                ]
            })
            .spawn()
            .map_err(|e| format!("Could not start Roblox: {e}"))?;
    } else {
        std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", &uri])
            .spawn()
            .map_err(|e| format!("Could not start Roblox: {e}"))?;
    }

    // Wait for the new client process so we can supervise it. Some launchers start a
    // short-lived helper first, so confirm the process is still alive a few seconds later.
    for _ in 0..240 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if roblox_pids().difference(&before).next().is_some() {
            std::thread::sleep(std::time::Duration::from_secs(4));
            let now = roblox_pids();
            if let Some(pid) = now.difference(&before).max() {
                return Ok(*pid);
            }
        }
    }
    Err("Roblox did not start in time (is it installed?)".into())
}

// ---- Low resource mode ----

/// FFlags applied by low resource mode: 20 FPS cap and the lowest graphics settings.
fn low_flags() -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::json;
    vec![
        ("DFIntTaskSchedulerTargetFps", json!(20)),
        ("FIntRomarkStartWithGraphicQualityLevel", json!(1)),
        ("DFIntDebugFRMQualityLevelOverride", json!(1)),
        ("FIntDebugForceMSAASamples", json!(0)),
        ("FFlagDisablePostFx", json!(true)),
        ("FIntRenderShadowIntensity", json!(0)),
        ("FIntFRMMinGrassDistance", json!(0)),
        ("FIntFRMMaxGrassDistance", json!(0)),
        ("DFIntCSGLevelOfDetailSwitchingDistance", json!(0)),
    ]
}

/// Writes (or removes) the low-resource FFlags in the installed client's ClientAppSettings.json.
/// Other flags already in the file are kept. Bootstrappers that manage their own flags
/// (Bloxstrap/Fishstrap) may overwrite this file.
pub fn apply_low_resource(on: bool) -> Result<(), String> {
    let dir = roblox_install_dir().filter(|p| p.is_dir()).ok_or("Roblox install folder not found")?;
    let folder = dir.join("ClientSettings");
    let file = folder.join("ClientAppSettings.json");
    let mut map: serde_json::Map<String, serde_json::Value> = std::fs::read_to_string(&file)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    for (k, v) in low_flags() {
        if on {
            map.insert(k.to_string(), v);
        } else {
            map.remove(k);
        }
    }
    if !on && map.is_empty() {
        let _ = std::fs::remove_file(&file);
        return Ok(());
    }
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let text = serde_json::to_string_pretty(&map).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("Could not write client settings: {e}"))
}

/// Lowers a client's CPU priority and trims its working set (RAM).
pub fn throttle(pid: u32) {
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_SET_INFORMATION,
        PROCESS_SET_QUOTA, SetPriorityClass,
    };
    use windows::Win32::Foundation::CloseHandle;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_SET_INFORMATION | PROCESS_SET_QUOTA | PROCESS_QUERY_INFORMATION, false, pid) else {
            return;
        };
        let _ = SetPriorityClass(h, BELOW_NORMAL_PRIORITY_CLASS);
        let _ = EmptyWorkingSet(h);
        let _ = CloseHandle(h);
    }
}

// ---- Roblox installation ----

/// The program registered to open `roblox-player:` links (Roblox itself, Fishstrap, Bloxstrap...).
fn protocol_handler() -> Option<std::path::PathBuf> {
    use std::os::windows::process::CommandExt;
    for key in [
        r"HKCU\Software\Classes\roblox-player\shell\open\command",
        r"HKCR\roblox-player\shell\open\command",
    ] {
        let Ok(out) = std::process::Command::new("reg")
            .args(["query", key, "/ve"])
            .creation_flags(NO_WINDOW)
            .output()
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(line) = text.lines().find(|l| l.contains("REG_SZ")) {
            let val = line.split("REG_SZ").nth(1)?.trim();
            let exe = match val.strip_prefix('"') {
                Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
                None => val.split(' ').next().unwrap_or("").to_string(),
            };
            let p = std::path::PathBuf::from(exe);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// User-chosen Roblox location; empty means auto-detect.
pub static CUSTOM_PATH: Mutex<String> = Mutex::new(String::new());

/// Accepts a version folder, a `Versions` folder (newest version wins) or the player exe itself.
fn resolve_custom(raw: &str) -> Option<std::path::PathBuf> {
    let raw = raw.trim().trim_matches('"');
    if raw.is_empty() {
        return None;
    }
    let p = std::path::PathBuf::from(raw);
    if p.is_file() {
        return p.parent().map(|d| d.to_path_buf());
    }
    if p.join("RobloxPlayerBeta.exe").is_file() {
        return Some(p);
    }
    let mut found: Vec<_> = std::fs::read_dir(&p)
        .ok()?
        .flatten()
        .filter(|e| e.path().join("RobloxPlayerBeta.exe").is_file())
        .collect();
    found.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
    found.pop().map(|e| e.path())
}

/// Folders that hold `version-*` directories (official Roblox and common bootstrappers).
fn version_bases() -> Vec<(&'static str, std::path::PathBuf)> {
    let mut bases = vec![("Roflux", crate::rdd::versions_dir())];
    if let Some(d) = dirs::data_local_dir() {
        for name in ["Roblox", "Fishstrap", "Bloxstrap"] {
            bases.push((name, d.join(name).join("Versions")));
        }
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(p) = std::env::var_os(var) {
            bases.push(("Roblox", std::path::PathBuf::from(p).join("Roblox").join("Versions")));
        }
    }
    bases
}

/// An installed Roblox player version.
pub struct Version {
    /// Full path of the version folder (used as the selection key).
    pub key: String,
    /// Human readable, e.g. "Fishstrap · version-1a2b3c".
    pub label: String,
    /// Downloaded by Roflux itself (can be deleted from the UI).
    pub deletable: bool,
}

/// All installed player versions, newest first.
pub fn installed_versions() -> Vec<Version> {
    let mut all = Vec::new();
    for (source, base) in version_bases() {
        let Ok(rd) = std::fs::read_dir(&base) else { continue };
        for e in rd.flatten() {
            if !e.path().join("RobloxPlayerBeta.exe").is_file() {
                continue;
            }
            let modified = e.metadata().and_then(|m| m.modified()).ok();
            let folder = e.file_name().to_string_lossy().to_string();
            let key = e.path().display().to_string();
            all.push((modified, Version { label: format!("{source} · {folder}"), key, deletable: source == "Roflux" }));
        }
    }
    all.sort_by(|a, b| b.0.cmp(&a.0));
    all.into_iter().map(|(_, v)| v).collect()
}

/// Version folder picked in the UI; empty means "latest" (auto).
pub static SELECTED_VERSION: Mutex<String> = Mutex::new(String::new());

/// Player exe of the selected version, if one is selected and still installed.
fn selected_exe() -> Option<std::path::PathBuf> {
    let sel = SELECTED_VERSION.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if sel.is_empty() {
        return None;
    }
    let exe = std::path::PathBuf::from(sel).join("RobloxPlayerBeta.exe");
    exe.is_file().then_some(exe)
}

/// Finds an installed Roblox (official, or via a bootstrapper such as Fishstrap/Bloxstrap).
/// Returns the path of the player folder or the launcher program.
pub fn roblox_install_dir() -> Option<std::path::PathBuf> {
    if let Some(exe) = selected_exe() {
        return exe.parent().map(|p| p.to_path_buf());
    }
    let custom = CUSTOM_PATH.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(p) = resolve_custom(&custom) {
        return Some(p);
    }
    for (_, base) in version_bases() {
        let Ok(rd) = std::fs::read_dir(&base) else { continue };
        let mut found: Vec<_> = rd
            .flatten()
            .filter(|e| e.path().join("RobloxPlayerBeta.exe").is_file())
            .collect();
        found.sort_by_key(|e| e.metadata().and_then(|m| m.modified()).ok());
        if let Some(e) = found.pop() {
            return Some(e.path());
        }
    }
    // Fall back to whatever handles roblox-player: links.
    protocol_handler()
}

/// Downloads the official Roblox installer and runs it, then waits for it to finish.
pub fn install_roblox() -> Result<(), String> {
    let c = reqwest::blocking::Client::builder()
        .user_agent(UA)
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| e.to_string())?;
    let bytes = c
        .get("https://www.roblox.com/download/client")
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| format!("Download failed: {e}"))?
        .bytes()
        .map_err(|e| format!("Download failed: {e}"))?;
    if bytes.len() < 1_000_000 || &bytes[..2] != b"MZ" {
        return Err("Downloaded file is not a valid installer".into());
    }
    let path = std::env::temp_dir().join("RobloxPlayerInstaller.exe");
    std::fs::write(&path, &bytes).map_err(|e| format!("Could not save installer: {e}"))?;
    let status = std::process::Command::new(&path)
        .status()
        .map_err(|e| format!("Could not run installer: {e}"))?;
    let _ = std::fs::remove_file(&path);
    if !status.success() {
        return Err(format!("Installer exited with {status}"));
    }
    // The installer may finish extracting a moment after it returns.
    for _ in 0..30 {
        if roblox_install_dir().is_some() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
    Err("Installer finished but Roblox was not found".into())
}

// ---- Multi-instance ----
//
// Roblox refuses to start a second client because of two named kernel objects:
// `ROBLOX_singletonMutex` and `ROBLOX_singletonEvent`. We (1) hold the mutex ourselves so a
// client started after Roflux is allowed, and (2) close those handles inside every Roblox
// client that is already running, so new clients can start next to them.

mod nt {
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        pub fn NtQuerySystemInformation(class: u32, info: *mut u8, len: u32, ret: *mut u32) -> i32;
        pub fn NtQueryObject(
            handle: isize,
            class: u32,
            info: *mut u8,
            len: u32,
            ret: *mut u32,
        ) -> i32;
    }
}

#[repr(C)]
struct HandleEntry {
    object: usize,
    pid: usize,
    handle: usize,
    access: u32,
    backtrace: u16,
    type_index: u16,
    attributes: u32,
    reserved: u32,
}

fn object_string(h: isize, class: u32) -> Option<String> {
    // UNICODE_STRING { u16 len; u16 max; ptr } followed by the characters.
    let mut buf = vec![0u8; 1024];
    let mut ret = 0u32;
    let st = unsafe { nt::NtQueryObject(h, class, buf.as_mut_ptr(), buf.len() as u32, &mut ret) };
    if st != 0 {
        return None;
    }
    let len = u16::from_le_bytes([buf[0], buf[1]]) as usize;
    let ptr = usize::from_le_bytes(buf[8..16].try_into().ok()?) as *const u16;
    if ptr.is_null() || len == 0 {
        return Some(String::new());
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len / 2) };
    Some(String::from_utf16_lossy(slice))
}

/// Finds named Mutant/Event handles whose name ends with one of `names` inside `pids`.
/// If `close` is true they are closed in the owning process. Returns a log of what was found.
pub fn singleton_handles(pids: &std::collections::HashSet<u32>, names: &[&str], close: bool) -> Vec<String> {
    use std::collections::HashMap;
    use windows::Win32::Foundation::{CloseHandle, DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

    let mut log = Vec::new();
    if pids.is_empty() {
        return log;
    }
    // Snapshot of every handle in the system (grow the buffer until it fits).
    let mut size = 4usize << 20;
    let mut buf;
    loop {
        buf = vec![0u8; size];
        let mut ret = 0u32;
        let st = unsafe { nt::NtQuerySystemInformation(64, buf.as_mut_ptr(), size as u32, &mut ret) };
        if st == 0 {
            break;
        }
        if st as u32 == 0xC000_0004 && size < (1usize << 30) {
            size *= 2;
            continue;
        }
        log.push(format!("NtQuerySystemInformation failed: {st:#x}"));
        return log;
    }
    let count = usize::from_le_bytes(buf[0..8].try_into().unwrap());
    let base = 16usize;
    let me = unsafe { GetCurrentProcess() };
    let mut procs: HashMap<u32, Option<HANDLE>> = HashMap::new();
    let mut type_cache: HashMap<u16, bool> = HashMap::new();

    for i in 0..count {
        let off = base + i * std::mem::size_of::<HandleEntry>();
        if off + std::mem::size_of::<HandleEntry>() > buf.len() {
            break;
        }
        let e = unsafe { &*(buf.as_ptr().add(off) as *const HandleEntry) };
        let pid = e.pid as u32;
        if !pids.contains(&pid) {
            continue;
        }
        let proc = *procs.entry(pid).or_insert_with(|| unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid).ok() });
        let Some(proc) = proc else {
            continue;
        };
        let mut dup = HANDLE::default();
        let ok = unsafe { DuplicateHandle(proc, HANDLE(e.handle as *mut _), me, &mut dup, 0, false, DUPLICATE_SAME_ACCESS) };
        if ok.is_err() {
            continue;
        }
        let dh = dup.0 as isize;
        // Only ask for names of Mutant/Event objects (naming other types, e.g. pipes, can hang).
        let wanted = *type_cache.entry(e.type_index).or_insert_with(|| {
            matches!(object_string(dh, 2).as_deref(), Some("Mutant") | Some("Event"))
        });
        let name = if wanted { object_string(dh, 1) } else { None };
        unsafe { let _ = CloseHandle(dup); }
        let Some(name) = name else { continue };
        if names.iter().any(|n| name.ends_with(n)) {
            if close {
                let r = unsafe {
                    DuplicateHandle(proc, HANDLE(e.handle as *mut _), HANDLE::default(), std::ptr::null_mut(), 0, false, DUPLICATE_CLOSE_SOURCE)
                };
                log.push(format!("pid {pid}: {name} -> close {}", if r.is_ok() { "ok" } else { "FAILED" }));
            } else {
                log.push(format!("pid {pid}: {name}"));
            }
        }
    }
    for (_, p) in procs {
        if let Some(h) = p {
            unsafe { let _ = CloseHandle(h); }
        }
    }
    log
}

const SINGLETONS: [&str; 2] = ["ROBLOX_singletonMutex", "ROBLOX_singletonEvent"];

/// Frees the singleton objects in every running Roblox client so another can start.
pub fn release_singletons() -> Vec<String> {
    singleton_handles(&roblox_pids(), &SINGLETONS, true)
}

struct SendHandle(#[allow(dead_code)] windows::Win32::Foundation::HANDLE);
unsafe impl Send for SendHandle {}
static MUTEX: Mutex<Option<SendHandle>> = Mutex::new(None);

pub fn set_multi_instance(on: bool) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::w;
    let mut g = MUTEX.lock().unwrap();
    if on && g.is_none() {
        if let Ok(h) = unsafe { CreateMutexW(None, true, w!("ROBLOX_singletonMutex")) } {
            *g = Some(SendHandle(h));
        }
    } else if !on {
        if let Some(h) = g.take() {
            unsafe { let _ = CloseHandle(h.0); }
        }
    }
}

/// Debug helper: lists singleton handles in Roblox clients and in this process.
pub fn debug_dump() -> String {
    let mut pids = roblox_pids();
    pids.insert(std::process::id());
    let mut out = format!("pids: {pids:?}\n");
    for l in singleton_handles(&pids, &SINGLETONS, false) {
        out += &l;
        out += "\n";
    }
    if std::env::args().any(|a| a == "--close") {
        out += "-- closing --\n";
        for l in singleton_handles(&pids, &SINGLETONS, true) {
            out += &l;
            out += "\n";
        }
        out += "-- after --\n";
        for l in singleton_handles(&pids, &SINGLETONS, false) {
            out += &l;
            out += "\n";
        }
    }
    out
}

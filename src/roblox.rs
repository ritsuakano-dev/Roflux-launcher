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

fn client() -> reqwest::blocking::Client {
    reqwest::blocking::Client::builder()
        .user_agent(UA)
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .expect("http client")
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

pub fn roblox_pids() -> std::collections::HashSet<u32> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq RobloxPlayerBeta.exe", "/FO", "CSV", "/NH"])
        .creation_flags(NO_WINDOW)
        .output();
    let Ok(out) = out else { return Default::default() };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split(',').nth(1)?.trim().trim_matches('"').parse::<u32>().ok())
        .collect()
}

pub fn kill(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .creation_flags(NO_WINDOW)
        .output();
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
    std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", &uri])
        .spawn()
        .map_err(|e| format!("Could not start Roblox: {e}"))?;

    // Wait for the new client process so we can supervise it.
    for _ in 0..90 {
        std::thread::sleep(std::time::Duration::from_millis(500));
        if let Some(pid) = roblox_pids().difference(&before).next() {
            return Ok(*pid);
        }
    }
    Err("Roblox did not start (is it installed?)".into())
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

/// Finds an installed Roblox (official, or via a bootstrapper such as Fishstrap/Bloxstrap).
/// Returns the path of the player folder or the launcher program.
pub fn roblox_install_dir() -> Option<std::path::PathBuf> {
    let mut bases = Vec::new();
    if let Some(d) = dirs::data_local_dir() {
        for name in ["Roblox", "Fishstrap", "Bloxstrap"] {
            bases.push(d.join(name).join("Versions"));
        }
    }
    for var in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(p) = std::env::var_os(var) {
            bases.push(std::path::PathBuf::from(p).join("Roblox").join("Versions"));
        }
    }
    for base in bases {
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

// ---- Multi-instance: hold Roblox's singleton mutex so extra clients may start ----

struct SendHandle(#[allow(dead_code)] windows::Win32::Foundation::HANDLE);
unsafe impl Send for SendHandle {}
static MUTEX: Mutex<Option<(SendHandle, SendHandle)>> = Mutex::new(None);

pub fn set_multi_instance(on: bool) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{CreateEventW, CreateMutexW};
    use windows::core::w;
    let mut g = MUTEX.lock().unwrap();
    if on && g.is_none() {
        let m = unsafe { CreateMutexW(None, true, w!("ROBLOX_singletonMutex")) };
        let e = unsafe { CreateEventW(None, false, false, w!("ROBLOX_singletonEvent")) };
        if let (Ok(m), Ok(e)) = (m, e) {
            *g = Some((SendHandle(m), SendHandle(e)));
        }
    } else if !on {
        if let Some(h) = g.take() {
            unsafe {
                let _ = CloseHandle((h.0).0);
                let _ = CloseHandle((h.1).0);
            }
        }
    }
}

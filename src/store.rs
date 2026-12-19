use crate::dpapi;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone)]
pub struct Account {
    pub id: u64,
    pub name: String,
    pub display: String,
    /// DPAPI-encrypted cookie, hex encoded.
    pub cookie_enc: String,
}

impl Account {
    pub fn new(id: u64, name: String, display: String, cookie: &str) -> Option<Self> {
        let enc = dpapi::protect(cookie.as_bytes())?;
        Some(Self { id, name, display, cookie_enc: hex(&enc) })
    }

    pub fn cookie(&self) -> String {
        unhex(&self.cookie_enc)
            .and_then(|b| dpapi::unprotect(&b))
            .and_then(|b| String::from_utf8(b).ok())
            .unwrap_or_default()
    }
}

/// A running, supervised Roblox client.
pub struct Session {
    pub pid: u32,
    pub place: u64,
    pub job: Option<String>,
    pub launched: std::time::Instant,
    pub misses: u32,
    /// Roblox PIDs that existed before this client was launched (never adopt those).
    pub before: std::collections::HashSet<u32>,
}

#[derive(Serialize, Deserialize, Default)]
pub struct Store {
    #[serde(default)]
    pub job_id: String,
    #[serde(default)]
    pub auto_rejoin: bool,
    #[serde(default = "yes")]
    pub check_on_start: bool,
    #[serde(default = "d15")]
    pub check_interval: u64,
    #[serde(default = "d3")]
    pub rejoin_delay: u64,
    #[serde(default = "d5")]
    pub max_retries: u32,
    /// Cap FPS at 20, lowest graphics, low process priority and trimmed RAM.
    #[serde(default)]
    pub low_resource: bool,
    /// Manual Roblox location (version folder, Versions folder or exe). Empty = auto-detect.
    #[serde(default)]
    pub roblox_path: String,
    /// Chosen Roblox version folder (full path). Empty = latest.
    #[serde(default)]
    pub roblox_version: String,
    #[serde(skip)]
    pub sessions: HashMap<u64, Session>,
    pub accounts: Vec<Account>,
    pub place_id: String,
    pub multi_instance: bool,
    /// Runtime-only session status: 1 = valid, 2 = expired.
    #[serde(skip)]
    pub status: HashMap<u64, i32>,
}

pub fn dir() -> PathBuf {
    let d = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("Roflux");
    let _ = std::fs::create_dir_all(d.join("avatars"));
    d
}

impl Store {
    pub fn load() -> Self {
        std::fs::read_to_string(dir().join("accounts.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| Store { multi_instance: true, auto_rejoin: true, check_on_start: true, check_interval: 15, rejoin_delay: 3, max_retries: 5, ..Default::default() })
    }

    pub fn save(&self) {
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(dir().join("accounts.json"), s);
        }
    }

    pub fn upsert(&mut self, acc: Account) {
        match self.accounts.iter_mut().find(|a| a.id == acc.id) {
            Some(existing) => *existing = acc,
            None => self.accounts.push(acc),
        }
    }
}

pub fn read_avatar(id: u64) -> Option<Vec<u8>> {
    std::fs::read(dir().join("avatars").join(format!("{id}.png"))).ok()
}

pub fn write_avatar(id: u64, bytes: &[u8]) {
    let _ = std::fs::write(dir().join("avatars").join(format!("{id}.png")), bytes);
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn yes() -> bool { true }
fn d15() -> u64 { 15 }
fn d3() -> u64 { 3 }
fn d5() -> u32 { 5 }

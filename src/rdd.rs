//! Roblox deployment downloader (the RDD engine, rebuilt blocking + std-only for Roflux).
//!
//! Downloads a Roblox *player* build straight from Roblox's CDN, extracts it into
//! `<Roflux data>/Versions/<version-hash>` and writes `AppSettings.xml`, so the folder can be
//! launched directly (this is what makes downgrading work: the roblox-player: handler would
//! always start the newest build).
//!
//! Low-cache design: nothing is kept besides the final folder. Each package is downloaded to a
//! temporary `.part` file, extracted and deleted right away, and the whole install is staged in a
//! hidden folder that is renamed into place only when complete (a failed run leaves nothing behind).

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

const HOST: &str = "https://setup-aws.rbxcdn.com";
const API: &str = "https://weao.gg/api";
const PARALLEL: usize = 6;
const ATTEMPTS: u32 = 3;

type R<T> = Result<T, String>;

fn e<E: std::fmt::Display>(x: E) -> String {
    x.to_string()
}

#[derive(Default)]
pub struct Progress {
    pub loaded: AtomicU64,
    pub total: AtomicU64,
    msg: Mutex<String>,
}

impl Progress {
    fn say(&self, s: impl Into<String>) {
        *self.msg.lock().unwrap_or_else(|x| x.into_inner()) = s.into();
    }
    pub fn status(&self) -> String {
        self.msg.lock().unwrap_or_else(|x| x.into_inner()).clone()
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Relaxed);
        if t == 0 { 0.0 } else { (self.loaded.load(Relaxed) as f32 / t as f32).min(1.0) }
    }
}

fn client() -> R<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent("Roflux")
        .connect_timeout(Duration::from_secs(15))
        .timeout(None) // whole-request timeout would kill big downloads
        .build()
        .map_err(e)
}

/// Where downloaded Roblox versions live.
pub fn versions_dir() -> PathBuf {
    crate::store::dir().join("Versions")
}

/// `latest`, `previous` (the downgrade target) or `custom` (explicit hash). Returns `version-xxxxxxxx`.
pub fn resolve(kind: &str, hash: &str) -> R<String> {
    let c = client()?;
    let ver = match kind {
        "custom" => hash.trim().to_lowercase(),
        "previous" => api_version(&c, "past")
            .map_err(|m| format!("Could not fetch the previous version: {m} (weao.gg may need a VPN/WARP)"))?,
        _ => match api_version(&c, "current") {
            Ok(v) => v,
            Err(_) => c
                .get(format!("{HOST}/version"))
                .send()
                .and_then(|r| r.error_for_status())
                .map_err(e)?
                .text()
                .map_err(e)?
                .trim()
                .to_string(),
        },
    };
    let ver = ver.trim().to_lowercase();
    let ver = if ver.starts_with("version-") { ver } else { format!("version-{ver}") };
    // The name becomes a folder name: only allow what a real version hash contains.
    if ver.len() < 12 || !ver.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err("That is not a valid version hash".into());
    }
    Ok(ver)
}

fn api_version(c: &reqwest::blocking::Client, which: &str) -> R<String> {
    let v: serde_json::Value = c
        .get(format!("{API}/versions/{which}"))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(e)?
        .json()
        .map_err(e)?;
    v["Windows"].as_str().map(str::to_string).ok_or_else(|| "version missing in API response".into())
}

/// Folder inside the install each player package is extracted to.
fn extract_root(pkg: &str) -> Option<&'static str> {
    Some(match pkg {
        "RobloxApp.zip" | "redist.zip" | "WebView2.zip" => "",
        "WebView2RuntimeInstaller.zip" => "WebView2RuntimeInstaller/",
        "shaders.zip" => "shaders/",
        "ssl.zip" => "ssl/",
        "content-avatar.zip" => "content/avatar/",
        "content-configs.zip" => "content/configs/",
        "content-fonts.zip" => "content/fonts/",
        "content-sky.zip" => "content/sky/",
        "content-sounds.zip" => "content/sounds/",
        "content-textures2.zip" => "content/textures/",
        "content-models.zip" => "content/models/",
        "content-platform-fonts.zip" => "PlatformContent/pc/fonts/",
        "content-platform-dictionaries.zip" => "PlatformContent/pc/shared_compression_dictionaries/",
        "content-terrain.zip" => "PlatformContent/pc/terrain/",
        "content-textures3.zip" => "PlatformContent/pc/textures/",
        "extracontent-luapackages.zip" => "ExtraContent/LuaPackages/",
        "extracontent-translations.zip" => "ExtraContent/translations/",
        "extracontent-models.zip" => "ExtraContent/models/",
        "extracontent-textures.zip" => "ExtraContent/textures/",
        "extracontent-places.zip" => "ExtraContent/places/",
        _ => return None,
    })
}

/// Runs `f` over `items` on up to `PARALLEL` threads; stops handing out work after the first error.
fn par<T: Sync>(items: &[T], f: impl Fn(&T) -> R<()> + Sync) -> R<()> {
    let next = AtomicUsize::new(0);
    let err: Mutex<Option<String>> = Mutex::new(None);
    std::thread::scope(|s| {
        for _ in 0..PARALLEL.min(items.len()) {
            s.spawn(|| loop {
                if err.lock().unwrap().is_some() {
                    break;
                }
                let Some(it) = items.get(next.fetch_add(1, Relaxed)) else { break };
                if let Err(m) = f(it) {
                    err.lock().unwrap().get_or_insert(m);
                    break;
                }
            });
        }
    });
    err.into_inner().unwrap().map_or(Ok(()), Err)
}

/// Streams `url` into `path`, retrying a few times. Progress is rolled back on a failed attempt.
fn fetch(c: &reqwest::blocking::Client, url: &str, path: &Path, prog: &Progress) -> R<()> {
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(600 * attempt as u64));
        }
        let mut got = 0u64;
        let res = (|| -> R<()> {
            let mut r = c.get(url).send().map_err(e)?;
            if !r.status().is_success() {
                return Err(format!("HTTP {}", r.status().as_u16()));
            }
            let mut f = BufWriter::with_capacity(256 * 1024, File::create(path).map_err(e)?);
            let mut buf = vec![0u8; 128 * 1024];
            loop {
                let n = r.read(&mut buf).map_err(e)?;
                if n == 0 {
                    break;
                }
                f.write_all(&buf[..n]).map_err(e)?;
                got += n as u64;
                prog.loaded.fetch_add(n as u64, Relaxed);
            }
            f.flush().map_err(e)
        })();
        match res {
            Ok(()) => return Ok(()),
            Err(m) => {
                prog.loaded.fetch_sub(got, Relaxed);
                if m == "HTTP 404" {
                    return Err(m);
                }
                last = m;
            }
        }
    }
    Err(last)
}

/// `root` + zip entry name as a safe relative path (no `..`, no drive letters, `\` or `/` separators).
fn safe_rel(root: &str, raw: &str) -> Option<PathBuf> {
    let mut p = PathBuf::new();
    for part in root.split('/').chain(raw.split(['/', '\\'])) {
        match part {
            "" | "." => {}
            ".." => return None,
            s if s.contains(':') => return None,
            s => p.push(s),
        }
    }
    (p.components().count() > 0).then_some(p)
}

fn extract(part: &Path, dest: &Path, root: &str, seen: &Mutex<HashSet<String>>) -> R<usize> {
    let mut ar = zip::ZipArchive::new(BufReader::new(File::open(part).map_err(e)?)).map_err(e)?;
    let mut n = 0;
    for i in 0..ar.len() {
        let mut f = ar.by_index(i).map_err(e)?;
        let raw = f.name().map_err(e)?.to_string();
        if raw.ends_with('/') || raw.ends_with('\\') {
            continue;
        }
        let Some(rel) = safe_rel(root, &raw) else { continue };
        // First package to provide a file wins (same rule as the original RDD).
        if !seen.lock().unwrap().insert(rel.to_string_lossy().to_lowercase()) {
            continue;
        }
        let out = dest.join(rel);
        if let Some(dir) = out.parent() {
            fs::create_dir_all(dir).map_err(e)?;
        }
        let mut w = BufWriter::with_capacity(256 * 1024, File::create(&out).map_err(e)?);
        io::copy(&mut f, &mut w).map_err(e)?;
        w.flush().map_err(e)?;
        n += 1;
    }
    Ok(n)
}

fn install(c: &reqwest::blocking::Client, ver: &str, stage: &Path, prog: &Progress) -> R<()> {
    prog.say(format!("Fetching manifest for {ver}"));
    let manifest = c
        .get(format!("{HOST}/{ver}-rbxPkgManifest.txt"))
        .send()
        .map_err(e)?;
    if manifest.status().as_u16() == 404 {
        return Err("Version not found (404). It may have been removed from Roblox's CDN.".into());
    }
    let manifest = manifest.error_for_status().map_err(e)?.text().map_err(e)?;
    let lines: Vec<&str> = manifest.lines().map(str::trim).collect();
    if lines.first() != Some(&"v0") {
        return Err("Unknown rbxPkgManifest format".into());
    }
    if !lines.contains(&"RobloxApp.zip") {
        return Err("That version is not a Roblox player build".into());
    }
    let pkgs: Vec<(usize, String)> =
        lines.iter().filter(|l| l.ends_with(".zip")).enumerate().map(|(i, s)| (i, s.to_string())).collect();

    // Total size up front so the progress bar never jumps backwards.
    prog.say("Checking download size");
    par(&pkgs, |(_, pkg)| {
        if let Ok(r) = c.head(format!("{HOST}/{ver}-{pkg}")).send() {
            if let Some(len) = r.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok()) {
                prog.total.fetch_add(len, Relaxed);
            }
        }
        Ok(())
    })?;

    let tmp = stage.join(".dl");
    fs::create_dir_all(&tmp).map_err(e)?;
    let seen = Mutex::new(HashSet::new());
    let done = AtomicUsize::new(0);
    par(&pkgs, |(i, pkg)| {
        prog.say(format!("Downloading… {}/{} packages", done.load(Relaxed), pkgs.len()));
        let part = tmp.join(format!("{i}.part"));
        fetch(c, &format!("{HOST}/{ver}-{pkg}"), &part, prog).map_err(|m| format!("{pkg}: {m}"))?;
        match extract_root(pkg) {
            Some(root) => {
                extract(&part, stage, root, &seen).map_err(|m| format!("{pkg}: {m}"))?;
                let _ = fs::remove_file(&part);
            }
            // Unknown package: keep the zip untouched at the root.
            None => fs::rename(&part, stage.join(pkg)).map_err(e)?,
        }
        done.fetch_add(1, Relaxed);
        Ok(())
    })?;
    let _ = fs::remove_dir_all(&tmp);

    prog.say("Writing AppSettings.xml");
    fs::write(
        stage.join("AppSettings.xml"),
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Settings>\n    <ContentFolder>content</ContentFolder>\n    <BaseUrl>http://www.roblox.com</BaseUrl>\n</Settings>\n",
    )
    .map_err(e)?;
    if !stage.join("RobloxPlayerBeta.exe").is_file() {
        return Err("Download finished but RobloxPlayerBeta.exe is missing".into());
    }
    Ok(())
}

/// Downloads + extracts + sets up `ver`. Returns its folder (already installed versions are reused).
pub fn download(ver: &str, prog: &Progress) -> R<PathBuf> {
    let base = versions_dir();
    let dest = base.join(ver);
    if dest.join("RobloxPlayerBeta.exe").is_file() {
        return Ok(dest);
    }
    fs::create_dir_all(&base).map_err(e)?;
    let stage = base.join(format!(".{ver}.tmp"));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(e)?;
    let c = client()?;
    prog.loaded.store(0, Relaxed);
    prog.total.store(0, Relaxed);
    match install(&c, ver, &stage, prog) {
        Ok(()) => {
            let _ = fs::remove_dir_all(&dest); // leftovers of an earlier broken install
            fs::rename(&stage, &dest).map_err(|x| format!("Could not finalize install: {x}"))?;
            Ok(dest)
        }
        Err(m) => {
            let _ = fs::remove_dir_all(&stage);
            Err(m)
        }
    }
}

/// Deletes a downloaded version. Only folders inside `versions_dir()` can be removed.
pub fn delete(key: &str) -> R<()> {
    let p = PathBuf::from(key);
    let base = versions_dir();
    if p.parent() != Some(base.as_path()) {
        return Err("Only versions downloaded by Roflux can be deleted".into());
    }
    fs::remove_dir_all(&p).map_err(|x| format!("Could not delete (is Roblox still running?): {x}"))
}

/// Removes leftover staging folders from interrupted downloads.
pub fn clean_stale() {
    let Ok(rd) = fs::read_dir(versions_dir()) else { return };
    for ent in rd.flatten() {
        if ent.file_name().to_string_lossy().ends_with(".tmp") {
            let _ = fs::remove_dir_all(ent.path());
        }
    }
}

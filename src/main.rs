#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dpapi;
mod roblox;
mod store;

use slint::{ComponentHandle, Model, Image, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel, ModelRc};
use std::sync::{Arc, Mutex};
use std::time::Duration;

slint::include_modules!();

/// Thread-safe row; converted to `AccountItem` on the UI thread.
struct Row {
    id: String,
    name: String,
    display: String,
    avatar: Option<SharedPixelBuffer<Rgba8Pixel>>,
    status: i32,
    running: bool,
}

type Shared = Arc<Mutex<store::Store>>;

fn decode_avatar(bytes: &[u8]) -> Option<SharedPixelBuffer<Rgba8Pixel>> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(SharedPixelBuffer::clone_from_slice(img.as_raw(), img.width(), img.height()))
}

fn rows(store: &store::Store) -> Vec<Row> {
    store
        .accounts
        .iter()
        .map(|a| Row {
            id: a.id.to_string(),
            name: a.name.clone(),
            display: a.display.clone(),
            avatar: store::read_avatar(a.id).and_then(|b| decode_avatar(&b)),
            status: store.status.get(&a.id).copied().unwrap_or(0),
            running: store.sessions.contains_key(&a.id),
        })
        .collect()
}

fn push_rows(ui: &slint::Weak<AppWindow>, rows: Vec<Row>) {
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let items: Vec<AccountItem> = rows
            .into_iter()
            .map(|r| AccountItem {
                id: r.id.into(),
                initial: r.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default().into(),
                name: r.name.into(),
                display: r.display.into(),
                has_avatar: r.avatar.is_some(),
                avatar: r.avatar.map(Image::from_rgba8).unwrap_or_default(),
                status: r.status,
                busy: false,
                running: r.running,
                pos: 0,
            })
            .collect();
        ui.set_accounts(ModelRc::new(VecModel::from(items)));
        apply_filter(&ui);
    });
}

fn apply_filter(ui: &AppWindow) {
    let q = ui.get_search().to_lowercase();
    let model = ui.get_accounts();
    let mut n = 0;
    for i in 0..model.row_count() {
        if let Some(mut it) = model.row_data(i) {
            let hit = q.is_empty()
                || it.name.to_lowercase().contains(&q)
                || it.display.to_lowercase().contains(&q);
            let pos = if hit { n += 1; n - 1 } else { -1 };
            if it.pos != pos {
                it.pos = pos;
                model.set_row_data(i, it);
            }
        }
    }
    ui.set_visible_count(n);
}

fn set_busy(ui: &slint::Weak<AppWindow>, id: String, busy: bool) {
    let _ = ui.upgrade_in_event_loop(move |ui| {
        let model = ui.get_accounts();
        for i in 0..model.row_count() {
            if let Some(mut it) = model.row_data(i) {
                if it.id == id.as_str() {
                    it.busy = busy;
                    model.set_row_data(i, it);
                }
            }
        }
    });
}

fn toast(ui: &slint::Weak<AppWindow>, msg: impl Into<String>) {
    let msg: String = msg.into();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_toast(SharedString::from(msg));
        ui.set_toast_visible(true);
    });
    let ui2 = ui.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(3200));
        let _ = ui2.upgrade_in_event_loop(|ui| ui.set_toast_visible(false));
    });
}

fn check_all(store: &Shared, ui: &slint::Weak<AppWindow>) {
    let accounts: Vec<(u64, String)> = {
        let s = store.lock().unwrap();
        s.accounts.iter().map(|a| (a.id, a.cookie())).collect()
    };
    for (id, cookie) in accounts {
        let ok = roblox::authenticated_user(&cookie).is_ok();
        store.lock().unwrap().status.insert(id, if ok { 1 } else { 2 });
        let r = rows(&store.lock().unwrap());
        push_rows(ui, r);
    }
}

fn refresh_install_state(ui: &slint::Weak<AppWindow>) -> bool {
    let dir = roblox::roblox_install_dir();
    let ok = dir.is_some();
    let path = dir.map(|d| d.display().to_string()).unwrap_or_default();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_roblox_installed(ok);
        ui.set_roblox_path(path.into());
    });
    ok
}

fn run_install(weak: &slint::Weak<AppWindow>) {
    let _ = weak.upgrade_in_event_loop(|ui| ui.set_installing(true));
    toast(weak, "Downloading Roblox installer…");
    let res = roblox::install_roblox();
    let _ = weak.upgrade_in_event_loop(|ui| ui.set_installing(false));
    refresh_install_state(weak);
    match res {
        Ok(()) => toast(weak, "Roblox installed — you can launch now"),
        Err(e) => toast(weak, e),
    }
}

fn start_session(
    store: &Shared,
    weak: &slint::Weak<AppWindow>,
    uid: u64,
    place: u64,
    job: Option<String>,
) -> Result<(), String> {
    let cookie = {
        let s = store.lock().unwrap();
        s.accounts.iter().find(|a| a.id == uid).map(|a| a.cookie()).ok_or("Account not found")?
    };
    if store.lock().unwrap().multi_instance {
        let running = roblox::roblox_pids();
        let log = roblox::release_singletons();
        let report = format!(
            "running Roblox pids: {running:?}\n{}\n",
            if log.is_empty() { "no singleton handles found in running clients".to_string() } else { log.join("\n") }
        );
        let _ = std::fs::write(store::dir().join("multi.log"), &report);
        if !running.is_empty() {
            let closed = log.iter().filter(|l| l.ends_with("close ok")).count();
            let failed = log.iter().filter(|l| l.ends_with("FAILED")).count();
            toast(weak, format!("Multi-instance: closed {closed}, failed {failed}, running clients {}", running.len()));
        }
    }
    let low = store.lock().unwrap().low_resource;
    if low {
        if let Err(e) = roblox::apply_low_resource(true) {
            toast(weak, format!("Low resource mode: {e}"));
        }
    }
    let before = roblox::roblox_pids();
    let pid = match roblox::launch(&cookie, place, job.as_deref()) {
        Ok(p) => p,
        // Roblox may have started anyway (slow start): adopt it instead of launching again.
        Err(e) => match roblox::roblox_pids().difference(&before).max() {
            Some(p) => *p,
            None => return Err(e),
        },
    };
    if low {
        // Trim again once the game has loaded, since textures/meshes inflate RAM after joining.
        roblox::throttle(pid);
        std::thread::spawn(move || {
            for _ in 0..6 {
                std::thread::sleep(Duration::from_secs(20));
                roblox::throttle(pid);
            }
        });
    }
    store.lock().unwrap().sessions.insert(
        uid,
        store::Session { pid, place, job, launched: std::time::Instant::now(), misses: 0, before },
    );
    push_rows(weak, rows(&store.lock().unwrap()));
    Ok(())
}

/// If a new Roblox client appeared that belongs to no session, attach it to `uid` instead of launching another.
fn adopt(store: &Shared, uid: u64, pids: &std::collections::HashSet<u32>) -> bool {
    let mut s = store.lock().unwrap();
    let others: std::collections::HashSet<u32> =
        s.sessions.iter().filter(|(k, _)| **k != uid).map(|(_, v)| v.pid).collect();
    let Some(ss) = s.sessions.get_mut(&uid) else { return false };
    let cand = pids.iter().find(|p| !ss.before.contains(p) && !others.contains(p) && **p != ss.pid).copied();
    match cand {
        Some(np) => {
            ss.pid = np;
            ss.misses = 0;
            true
        }
        None => false,
    }
}

/// Watches running clients; rejoins the same place/job when one closes or the user was kicked.
fn spawn_monitor(store: Shared, weak: slint::Weak<AppWindow>) {
    std::thread::spawn(move || {
        let mut fails: std::collections::HashMap<u64, u32> = Default::default();
        loop {
            let interval = store.lock().unwrap().check_interval.max(5);
            std::thread::sleep(Duration::from_secs(interval));
            let snapshot: Vec<(u64, String, u32, u64, Option<String>, Duration, String)> = {
                let s = store.lock().unwrap();
                s.sessions
                    .iter()
                    .filter_map(|(uid, ss)| {
                        let a = s.accounts.iter().find(|a| a.id == *uid)?;
                        Some((*uid, a.cookie(), ss.pid, ss.place, ss.job.clone(),
                              ss.launched.elapsed(), a.display.clone()))
                    })
                    .collect()
            };
            if snapshot.is_empty() {
                continue;
            }
            let pids = roblox::roblox_pids();
            let auto = store.lock().unwrap().auto_rejoin;

            for (uid, cookie, pid, place, job, age, name) in snapshot {
                let past_grace = age > Duration::from_secs(120);
                let mut reason: Option<&str> = None;
                if !pids.contains(&pid) {
                    // A client we missed (slow start / helper process)? Adopt it, don't launch another.
                    if adopt(&store, uid, &pids) {
                        continue;
                    }
                    if age < Duration::from_secs(20) {
                        continue; // too soon to call it closed
                    }
                    reason = Some("closed");
                } else if past_grace {
                    match roblox::in_game(&cookie, uid) {
                        Ok(true) => {
                            if let Some(ss) = store.lock().unwrap().sessions.get_mut(&uid) { ss.misses = 0; }
                        }
                        Ok(false) => {
                            let m = {
                                let mut s = store.lock().unwrap();
                                s.sessions.get_mut(&uid).map(|ss| { ss.misses += 1; ss.misses }).unwrap_or(0)
                            };
                            if m >= 3 {
                                reason = Some("kicked");
                                roblox::kill(pid);
                            }
                        }
                        Err(e) if e.contains("401") => {
                            let mut s = store.lock().unwrap();
                            s.sessions.remove(&uid);
                            s.status.insert(uid, 2);
                            push_rows(&weak, rows(&s));
                            continue;
                        }
                        Err(_) => {}
                    }
                }
                let Some(reason) = reason else { continue };

                if !auto {
                    store.lock().unwrap().sessions.remove(&uid);
                    push_rows(&weak, rows(&store.lock().unwrap()));
                    toast(&weak, format!("{name}: Roblox {reason}"));
                    continue;
                }
                toast(&weak, format!("{name}: {reason} — rejoining…"));
                let (delay, max_retries) = { let s = store.lock().unwrap(); (s.rejoin_delay.max(1), s.max_retries) };
                std::thread::sleep(Duration::from_secs(delay));
                // The user may have pressed Stop (or a client appeared) while we waited.
                {
                    let still = store.lock().unwrap().sessions.get(&uid).map(|ss| ss.pid) == Some(pid);
                    if !still {
                        continue;
                    }
                }
                if adopt(&store, uid, &roblox::roblox_pids()) {
                    continue;
                }
                match start_session(&store, &weak, uid, place, job) {
                    Ok(()) => { fails.remove(&uid); }
                    Err(e) => {
                        let n = fails.entry(uid).or_insert(0);
                        *n += 1;
                        if *n >= max_retries {
                            fails.remove(&uid);
                            store.lock().unwrap().sessions.remove(&uid);
                            push_rows(&weak, rows(&store.lock().unwrap()));
                            toast(&weak, format!("{name}: gave up rejoining ({e})"));
                        }
                    }
                }
            }
        }
    });
}

fn main() -> Result<(), slint::PlatformError> {
    if std::env::args().any(|a| a == "--handles") {
        roblox::set_multi_instance(true);
        let _ = std::fs::write(std::env::temp_dir().join("roflux-handles.txt"), roblox::debug_dump());
        return Ok(());
    }
    let store: Shared = Arc::new(Mutex::new(store::Store::load()));
    let ui = AppWindow::new()?;
    let weak = ui.as_weak();

    {
        let s = store.lock().unwrap();
        ui.set_place_id(s.place_id.clone().into());
        ui.set_multi_instance(s.multi_instance);
        ui.set_low_resource(s.low_resource);
        ui.set_job_id(s.job_id.clone().into());
        ui.set_auto_rejoin(s.auto_rejoin);
        if s.multi_instance {
            roblox::set_multi_instance(true);
        }
        push_rows(&weak, rows(&s));
    }

    {
        let s = store.lock().unwrap();
        ui.set_check_on_start(s.check_on_start);
        ui.set_check_interval(s.check_interval as i32);
        ui.set_rejoin_delay(s.rejoin_delay as i32);
        ui.set_max_retries(s.max_retries as i32);
    }
    // Detect Roblox; verify sessions in the background on startup.
    {
        let (store, weak) = (store.clone(), weak.clone());
        std::thread::spawn(move || {
            refresh_install_state(&weak);
            if store.lock().unwrap().check_on_start {
                check_all(&store, &weak);
            }
        });
    }

    ui.on_add_account({
        let (store, weak) = (store.clone(), weak.clone());
        move |cookie| {
            let (store, weak) = (store.clone(), weak.clone());
            let cookie = cookie.to_string();
            let _ = weak.upgrade_in_event_loop(|ui| {
                ui.set_add_error("".into());
                ui.set_adding(true);
            });
            std::thread::spawn(move || {
                let result = roblox::add_account(&cookie);
                match result {
                    Ok((acc, avatar)) => {
                        if let Some(bytes) = avatar {
                            store::write_avatar(acc.id, &bytes);
                        }
                        let name = acc.display.clone();
                        {
                            let mut s = store.lock().unwrap();
                            s.status.insert(acc.id, 1);
                            s.upsert(acc);
                            s.save();
                        }
                        push_rows(&weak, rows(&store.lock().unwrap()));
                        let _ = weak.upgrade_in_event_loop(|ui| {
                            ui.set_add_error("".into());
                            ui.set_adding(false);
                        });
                        toast(&weak, format!("Added {name}"));
                    }
                    Err(e) => {
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            ui.set_add_error(e.into());
                            ui.set_adding(false);
                        });
                    }
                }
            });
        }
    });

    ui.on_remove_account({
        let (store, weak) = (store.clone(), weak.clone());
        move |id| {
            if let Ok(id) = id.parse::<u64>() {
                let mut s = store.lock().unwrap();
                s.accounts.retain(|a| a.id != id);
                s.status.remove(&id);
                s.save();
                push_rows(&weak, rows(&s));
            }
            toast(&weak, "Account removed");
        }
    });

    ui.on_launch_account({
        let (store, weak) = (store.clone(), weak.clone());
        move |id, place, job| {
            let (store, weak) = (store.clone(), weak.clone());
            let id_s = id.to_string();
            let place = place.trim().to_string();
            let job = job.trim().to_string();
            std::thread::spawn(move || {
                let Ok(uid) = id_s.parse::<u64>() else { return };

                if roblox::roblox_install_dir().is_none() {
                    toast(&weak, "Roblox is not installed — installing it now");
                    run_install(&weak);
                    return;
                }

                // Already running -> this click means "Stop".
                let existing = store.lock().unwrap().sessions.remove(&uid);
                if let Some(sess) = existing {
                    roblox::kill(sess.pid);
                    push_rows(&weak, rows(&store.lock().unwrap()));
                    toast(&weak, "Stopped");
                    return;
                }

                let Ok(place_id) = place.parse::<u64>() else {
                    toast(&weak, "Enter a valid Place ID in the sidebar first");
                    return;
                };
                {
                    let mut s = store.lock().unwrap();
                    s.place_id = place.clone();
                    s.job_id = job.clone();
                    s.save();
                }
                set_busy(&weak, id_s.clone(), true);
                let job = if job.is_empty() { None } else { Some(job) };
                match start_session(&store, &weak, uid, place_id, job) {
                    Ok(()) => toast(&weak, "Roblox launched"),
                    Err(e) => {
                        if e.contains("401") || e.contains("expired") {
                            store.lock().unwrap().status.insert(uid, 2);
                            push_rows(&weak, rows(&store.lock().unwrap()));
                        }
                        toast(&weak, e);
                    }
                }
                set_busy(&weak, id_s, false);
            });
        }
    });

    ui.on_rejoin_toggled({
        let store = store.clone();
        move |on| {
            let mut s = store.lock().unwrap();
            s.auto_rejoin = on;
            s.save();
        }
    });

    ui.on_install_roblox({
        let weak = weak.clone();
        move || {
            let weak = weak.clone();
            std::thread::spawn(move || run_install(&weak));
        }
    });

    ui.on_open_data_folder(|| {
        let _ = std::process::Command::new("explorer").arg(store::dir()).spawn();
    });

    ui.on_kill_all({
        let (store, weak) = (store.clone(), weak.clone());
        move || {
            let (store, weak) = (store.clone(), weak.clone());
            std::thread::spawn(move || {
                for pid in roblox::roblox_pids() {
                    roblox::kill(pid);
                }
                store.lock().unwrap().sessions.clear();
                push_rows(&weak, rows(&store.lock().unwrap()));
                toast(&weak, "All Roblox clients closed");
            });
        }
    });

    ui.on_settings_changed({
        let (store, weak) = (store.clone(), weak.clone());
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let multi = ui.get_multi_instance();
            let low = ui.get_low_resource();
            {
                let mut s = store.lock().unwrap();
                s.auto_rejoin = ui.get_auto_rejoin();
                s.check_on_start = ui.get_check_on_start();
                s.check_interval = ui.get_check_interval().max(5) as u64;
                s.rejoin_delay = ui.get_rejoin_delay().max(1) as u64;
                s.max_retries = ui.get_max_retries().max(1) as u32;
                let changed_multi = s.multi_instance != multi;
                s.multi_instance = multi;
                if s.low_resource != low {
                    s.low_resource = low;
                    let weak = weak.clone();
                    std::thread::spawn(move || match roblox::apply_low_resource(low) {
                        Ok(()) => toast(&weak, if low { "Low resource mode on (applies to next launch)" } else { "Low resource mode off" }),
                        Err(e) => toast(&weak, e),
                    });
                }
                s.save();
                if changed_multi {
                    roblox::set_multi_instance(multi);
                }
            }
        }
    });

    spawn_monitor(store.clone(), weak.clone());

    ui.on_search_changed({
        let weak = weak.clone();
        move |_| {
            if let Some(ui) = weak.upgrade() {
                apply_filter(&ui);
            }
        }
    });

    ui.on_refresh({
        let (store, weak) = (store.clone(), weak.clone());
        move || {
            let (store, weak) = (store.clone(), weak.clone());
            let _ = weak.upgrade_in_event_loop(|ui| ui.set_refreshing(true));
            std::thread::spawn(move || {
                check_all(&store, &weak);
                let _ = weak.upgrade_in_event_loop(|ui| ui.set_refreshing(false));
                toast(&weak, "Sessions checked");
            });
        }
    });

    ui.on_multi_toggled({
        let (store, weak) = (store.clone(), weak.clone());
        move |on| {
            roblox::set_multi_instance(on);
            let mut s = store.lock().unwrap();
            s.multi_instance = on;
            s.save();
            drop(s);
            toast(&weak, if on { "Multi-instance enabled" } else { "Multi-instance disabled" });
        }
    });

    ui.on_place_changed({
        let store = store.clone();
        move |p| {
            let mut s = store.lock().unwrap();
            s.place_id = p.to_string();
            s.save();
        }
    });

    ui.run()?;

    // persist last-typed place id
    let mut s = store.lock().unwrap();
    s.place_id = ui.get_place_id().to_string();
    s.job_id = ui.get_job_id().to_string();
    s.save();
    Ok(())
}

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod boost;
mod torrent;

use boost::{Boost, BoostView};
use dualdl_core::http::{self, HttpEngine, Status};
use dualdl_core::links::Links;
use librqbit::AddTorrent;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::Arc;
use std::time::Duration;
use tauri::{Emitter, Manager, State};
use torrent::Torrents;

struct Pending {
    name: String,
    error: Option<String>,
}

struct App {
    links: Links,
    http: Arc<HttpEngine>,
    torrents: Option<Arc<Torrents>>,
    torrent_err: Option<String>,
    pending: Mutex<HashMap<u64, Pending>>,
    next_pending: AtomicU64,
    dir: PathBuf,
    boost: Boost,
}

#[derive(Serialize, Clone)]
struct LinkView {
    ip: String,
    label: String,
    name: String,
    phone: bool,
    enabled: bool,
    rate: f64,
}

#[derive(Serialize, Clone)]
struct Share {
    ip: String,
    bytes: u64,
}

#[derive(Serialize, Clone)]
struct JobView {
    id: String,
    kind: &'static str,
    name: String,
    total: u64,
    done: u64,
    speed: f64,
    status: &'static str,
    error: Option<String>,
    shares: Vec<Share>,
    secs: f64,
}

#[derive(Serialize, Clone)]
struct Tick {
    links: Vec<LinkView>,
    jobs: Vec<JobView>,
    dir: String,
    notice: Option<String>,
    steam: BoostView,
}

fn tick(app: &App) -> Tick {
    let links = app
        .links
        .snapshot()
        .into_iter()
        .map(|l| LinkView {
            ip: l.ip.to_string(),
            label: l.label,
            name: l.name,
            phone: l.phone,
            enabled: l.enabled,
            rate: l.rate,
        })
        .collect();
    let mut jobs: Vec<JobView> = Vec::new();
    for (id, p) in app.pending.lock().iter() {
        jobs.push(JobView {
            id: format!("p{id}"),
            kind: "torrent",
            name: p.name.clone(),
            total: 0,
            done: 0,
            speed: 0.0,
            status: if p.error.is_some() {
                "error"
            } else {
                "probing"
            },
            error: p.error.clone(),
            shares: vec![],
            secs: 0.0,
        });
    }
    for j in app.http.jobs.lock().iter() {
        let st = j.status.lock().clone();
        let done = j.done();
        let speed = {
            let mut s = j.speed.lock();
            let dt = s.1.elapsed().as_secs_f64();
            if dt >= 0.2 {
                let inst = done.saturating_sub(s.0) as f64 / dt;
                s.2 = if st == Status::Active {
                    s.2 * 0.5 + inst * 0.5
                } else {
                    0.0
                };
                s.0 = done;
                s.1 = std::time::Instant::now();
            }
            s.2
        };
        jobs.push(JobView {
            id: format!("h{}", j.id),
            kind: "http",
            name: j.name.lock().clone(),
            total: j.total.load(Acquire),
            done,
            speed,
            status: match st {
                Status::Probing => "probing",
                Status::Active => "active",
                Status::Paused => "paused",
                Status::Done => "done",
                Status::Error(_) => "error",
            },
            error: if let Status::Error(e) = st {
                Some(e)
            } else {
                None
            },
            shares: j
                .link_bytes
                .lock()
                .iter()
                .map(|(ip, b)| Share {
                    ip: ip.to_string(),
                    bytes: b.load(Relaxed),
                })
                .collect(),
            secs: j.secs(),
        });
    }
    if let Some(t) = &app.torrents {
        for v in t.views() {
            jobs.push(JobView {
                id: format!("t{}", v.id),
                kind: "torrent",
                name: v.name,
                total: v.total,
                done: v.done,
                speed: v.speed,
                status: v.status,
                error: v.error,
                shares: vec![],
                secs: v.secs,
            });
        }
    }
    Tick {
        links,
        jobs,
        dir: app.dir.to_string_lossy().into_owned(),
        notice: app.torrent_err.clone(),
        steam: app.boost.view(),
    }
}

fn split_id(id: &str) -> Result<(char, u64), String> {
    let mut c = id.chars();
    let k = c.next().ok_or("bad id")?;
    Ok((k, c.as_str().parse().map_err(|_| "bad id")?))
}

fn add_torrent(app: &Arc<App>, add: AddTorrent<'static>, label: String) -> Result<(), String> {
    let Some(t) = app.torrents.clone() else {
        return Err(app
            .torrent_err
            .clone()
            .unwrap_or_else(|| "torrents unavailable".into()));
    };
    let pid = app.next_pending.fetch_add(1, AcqRel);
    app.pending.lock().insert(
        pid,
        Pending {
            name: label,
            error: None,
        },
    );
    let app = app.clone();
    tokio::spawn(async move {
        match t.add(add).await {
            Ok(_) => {
                app.pending.lock().remove(&pid);
            }
            Err(e) => {
                if let Some(p) = app.pending.lock().get_mut(&pid) {
                    p.error = Some(format!("{e:#}").chars().take(90).collect());
                }
            }
        }
    });
    Ok(())
}

#[tauri::command]
async fn add(text: String, app: State<'_, Arc<App>>) -> Result<usize, String> {
    let mut n = 0;
    for tok in text.split_whitespace() {
        let low = tok.to_lowercase();
        if low.starts_with("magnet:") {
            add_torrent(
                &app,
                AddTorrent::from_url(tok.to_string()),
                "Fetching magnet info…".into(),
            )?;
        } else if low.starts_with("http://") || low.starts_with("https://") {
            if low
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .ends_with(".torrent")
            {
                add_torrent(
                    &app,
                    AddTorrent::from_url(tok.to_string()),
                    http::guess_name(tok),
                )?;
            } else {
                app.http.add(tok.to_string());
            }
        } else {
            continue;
        }
        n += 1;
    }
    if n == 0 {
        return Err("That doesn't look like a link or magnet".into());
    }
    Ok(n)
}

#[tauri::command]
async fn add_file(path: String, app: State<'_, Arc<App>>) -> Result<(), String> {
    if !path.to_lowercase().ends_with(".torrent") {
        return Err("Only .torrent files can be dropped".into());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    let name = PathBuf::from(&path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    add_torrent(&app, AddTorrent::from_bytes(bytes), name)
}

#[tauri::command]
async fn act(id: String, action: String, app: State<'_, Arc<App>>) -> Result<(), String> {
    let (k, n) = split_id(&id)?;
    match k {
        'h' => {
            let Some(j) = app.http.get(n) else {
                return Ok(());
            };
            match action.as_str() {
                "pause" => app.http.pause(&j),
                "resume" => app.http.resume(&j),
                "remove" => app.http.remove(n),
                "open" => reveal(&j.path.lock()),
                _ => {}
            }
        }
        't' => {
            let t = app.torrents.clone().ok_or("torrents unavailable")?;
            let n = n as usize;
            let r = match action.as_str() {
                "pause" => t.pause(n).await,
                "resume" => t.resume(n).await,
                "remove" => t.remove(n).await,
                "open" => {
                    if let Some(v) = t.views().into_iter().find(|v| v.id == n) {
                        reveal(&v.path)
                    }
                    Ok(())
                }
                _ => Ok(()),
            };
            r.map_err(|e| format!("{e:#}"))?;
        }
        'p' => {
            if action == "remove" {
                app.pending.lock().remove(&n);
            }
        }
        _ => {}
    }
    Ok(())
}

#[tauri::command]
async fn set_link(ip: String, on: bool, app: State<'_, Arc<App>>) -> Result<(), String> {
    let ip: Ipv4Addr = ip.parse().map_err(|_| "bad ip")?;
    app.links.set_enabled(ip, on);
    links_changed(&app);
    Ok(())
}

#[tauri::command]
async fn steam_set(on: bool, force: bool, app: State<'_, Arc<App>>) -> Result<(), String> {
    if on {
        app.boost.enable(app.links.clone()).await
    } else {
        if app.boost.busy() && !force {
            return Err("busy".into());
        }
        app.boost.disable();
        Ok(())
    }
}

#[tauri::command]
async fn steam_fix(app: State<'_, Arc<App>>) -> Result<(), String> {
    app.boost.fix_stale()
}

#[tauri::command]
async fn open_dir(app: State<'_, Arc<App>>) -> Result<(), String> {
    let _ = std::fs::create_dir_all(&app.dir);
    let _ = std::process::Command::new("explorer").arg(&app.dir).spawn();
    Ok(())
}

fn reveal(p: &std::path::Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if p.exists() {
            let _ = std::process::Command::new("explorer")
                .raw_arg(format!("/select,\"{}\"", p.display()))
                .spawn();
        } else if let Some(d) = p.parent() {
            let _ = std::process::Command::new("explorer").arg(d).spawn();
        }
    }
    #[cfg(not(windows))]
    let _ = p;
}

/// `--add <url>` or bare links/magnets/.torrent paths (e.g. "Open with").
fn handle_args(app: &Arc<App>, args: &[String]) {
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        let u = if a == "--add" {
            match it.next() {
                Some(u) => u.clone(),
                None => break,
            }
        } else {
            a.clone()
        };
        let low = u.to_lowercase();
        if low.starts_with("magnet:")
            || ((low.starts_with("http://") || low.starts_with("https://"))
                && low.ends_with(".torrent"))
        {
            let _ = add_torrent(
                app,
                AddTorrent::from_url(u.clone()),
                "Fetching magnet info…".into(),
            );
        } else if low.starts_with("http://") || low.starts_with("https://") {
            app.http.add(u);
        } else if low.ends_with(".torrent") {
            if let Ok(b) = std::fs::read(&u) {
                let _ = add_torrent(
                    app,
                    AddTorrent::from_bytes(b),
                    u.rsplit(['\\', '/']).next().unwrap_or("torrent").into(),
                );
            }
        }
    }
}

fn links_changed(app: &Arc<App>) {
    let ips = app.links.enabled_ips();
    if let Some(t) = &app.torrents {
        t.set_links(ips);
    }
    app.http.on_links_changed();
}

fn main() {
    if boost::run_cli_mode() {
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|h, args, _cwd| {
            if let Some(app) = h.try_state::<Arc<App>>() {
                let app = app.inner().clone();
                let args: Vec<String> = args.into_iter().skip(1).collect();
                tauri::async_runtime::spawn(async move { handle_args(&app, &args) });
            }
            if let Some(w) = h.get_webview_window("main") {
                let _ = w.unminimize();
                let _ = w.show();
                let _ = w.set_focus();
            }
        }))
        .setup(|tapp| {
            let dir = dirs::download_dir()
                .unwrap_or_else(|| dirs::home_dir().unwrap_or_default())
                .join("DualDL");
            let data = dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("DualDL");
            std::fs::create_dir_all(&dir)?;
            std::fs::create_dir_all(&data)?;
            let app = tauri::async_runtime::block_on(async {
                let links = Links::default();
                links.rescan().await;
                let (torrents, torrent_err) = match Torrents::new(dir.clone(), &data).await {
                    Ok(t) => (Some(t), None),
                    Err(e) => (None, Some(format!("Torrents off: {e:#}"))),
                };
                let http = HttpEngine::new(links.clone(), dir.clone(), &data);
                let app = Arc::new(App {
                    links,
                    http,
                    torrents,
                    torrent_err,
                    pending: Mutex::new(HashMap::new()),
                    next_pending: AtomicU64::new(1),
                    dir,
                    boost: Boost::default(),
                });
                links_changed(&app);
                app
            });
            let args: Vec<String> = std::env::args().skip(1).collect();
            let dump = args
                .iter()
                .any(|a| a == "--dump")
                .then(|| data.join("state.json"));
            {
                let (a, args) = (app.clone(), args.clone());
                tauri::async_runtime::spawn(async move { handle_args(&a, &args) });
            }
            tapp.manage(app.clone());
            let scan = app.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    if scan.links.rescan().await {
                        links_changed(&scan);
                    }
                }
            });
            let handle = tapp.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut n: u64 = 0;
                let mut iv = tokio::time::interval(Duration::from_millis(100));
                loop {
                    iv.tick().await;
                    n += 1;
                    if n % 3 == 0 {
                        app.links.sample_rates();
                    }
                    if n % 20 == 0 {
                        app.http.save();
                    }
                    let t = tick(&app);
                    if let (Some(p), true) = (&dump, n % 10 == 0) {
                        let _ =
                            std::fs::write(p, serde_json::to_vec_pretty(&t).unwrap_or_default());
                    }
                    let _ = handle.emit("tick", t);
                }
            });
            Ok(())
        })
        .on_window_event(|w, e| {
            // Steam keeps using the cache address until it restarts, so never pull the proxy out
            // from under an active Steam download: hide and keep serving until Steam goes quiet.
            if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                if let Some(app) = w.try_state::<Arc<App>>() {
                    if app.boost.busy() {
                        api.prevent_close();
                        let _ = w.hide();
                        let (app, h) = (app.inner().clone(), w.app_handle().clone());
                        tauri::async_runtime::spawn(async move {
                            while app.boost.busy() {
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                            app.boost.disable();
                            app.http.save();
                            tokio::time::sleep(Duration::from_secs(4)).await; // let the guard clean up
                            h.exit(0);
                        });
                        return;
                    }
                    app.boost.disable();
                }
            }
            if let tauri::WindowEvent::Destroyed = e {
                if let Some(app) = w.try_state::<Arc<App>>() {
                    app.http.save();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            add, add_file, act, set_link, open_dir, steam_set, steam_fix
        ])
        .run(tauri::generate_context!())
        .expect("error while running DualDL");
}

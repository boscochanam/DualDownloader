#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod boost;
mod single;
mod torrent;
mod view;

use boost::{Boost, BoostView};
use dualdl_core::http::{self, HttpEngine, Status};
use dualdl_core::links::Links;
use librqbit::AddTorrent;
use parking_lot::Mutex;
use serde::Serialize;
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::*};
use std::sync::Arc;
use std::time::{Duration, Instant};
use torrent::Torrents;

struct Pending {
    name: String,
    error: Option<String>,
}

struct App {
    links: Links,
    http: Arc<HttpEngine>,
    /// Started in the background so the window never waits on it (DHT, ports, fastresume).
    torrents: tokio::sync::OnceCell<Result<Arc<Torrents>, String>>,
    data: PathBuf,
    pending: Mutex<HashMap<u64, Pending>>,
    next_pending: AtomicU64,
    dir: PathBuf,
    boost: Boost,
}

impl App {
    /// The torrent engine, starting it if needed; waits if a start is already running.
    async fn torrents(&self) -> Result<Arc<Torrents>, String> {
        self.torrents
            .get_or_init(|| async {
                Torrents::new(self.dir.clone(), &self.data)
                    .await
                    .map_err(|e| format!("Torrents off: {e:#}"))
            })
            .await
            .clone()
    }

    /// The torrent engine only if it is already up (never waits).
    fn torrents_now(&self) -> Option<&Arc<Torrents>> {
        self.torrents.get().and_then(|r| r.as_ref().ok())
    }
}

#[derive(Serialize, Clone)]
pub struct LinkView {
    pub ip: String,
    pub label: String,
    pub name: String,
    pub phone: bool,
    pub enabled: bool,
    pub rate: f64,
}

#[derive(Serialize, Clone)]
pub struct Share {
    pub ip: String,
    pub bytes: u64,
}

#[derive(Serialize, Clone)]
pub struct JobView {
    pub id: String,
    pub kind: &'static str,
    pub name: String,
    pub total: u64,
    pub done: u64,
    pub speed: f64,
    pub status: &'static str,
    pub error: Option<String>,
    pub shares: Vec<Share>,
    pub secs: f64,
}

#[derive(Serialize, Clone)]
pub struct Tick {
    pub links: Vec<LinkView>,
    pub jobs: Vec<JobView>,
    pub dir: String,
    pub notice: Option<String>,
    pub steam: BoostView,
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
    if let Some(t) = app.torrents_now() {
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
        notice: app.torrents.get().and_then(|r| r.as_ref().err().cloned()),
        steam: app.boost.view(),
    }
}

fn split_id(id: &str) -> Result<(char, u64), String> {
    let mut c = id.chars();
    let k = c.next().ok_or("bad id")?;
    Ok((k, c.as_str().parse().map_err(|_| "bad id")?))
}

fn add_torrent(app: &Arc<App>, add: AddTorrent<'static>, label: String) -> Result<(), String> {
    if let Some(Err(e)) = app.torrents.get() {
        return Err(e.clone());
    }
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
        let r = match app.torrents().await {
            Ok(t) => t.add(add).await.map_err(|e| format!("{e:#}")),
            Err(e) => Err(e),
        };
        match r {
            Ok(_) => {
                app.pending.lock().remove(&pid);
            }
            Err(e) => {
                if let Some(p) = app.pending.lock().get_mut(&pid) {
                    p.error = Some(e.chars().take(90).collect());
                }
            }
        }
    });
    Ok(())
}

fn add_text(app: &Arc<App>, text: &str) -> Result<usize, String> {
    let mut n = 0;
    for tok in text.split_whitespace() {
        let low = tok.to_lowercase();
        if low.starts_with("magnet:") {
            add_torrent(
                app,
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
                    app,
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

fn add_file(app: &Arc<App>, path: &str) -> Result<(), String> {
    if !path.to_lowercase().ends_with(".torrent") {
        return Err("Only .torrent files can be dropped".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let name = PathBuf::from(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    add_torrent(app, AddTorrent::from_bytes(bytes), name)
}

async fn act(app: Arc<App>, id: String, action: String) -> Result<(), String> {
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
            let t = app.torrents().await?;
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
        'p' if action == "remove" => {
            app.pending.lock().remove(&n);
        }
        _ => {}
    }
    Ok(())
}

fn set_link(app: &Arc<App>, ip: &str, on: bool) -> Result<(), String> {
    let ip: Ipv4Addr = ip.parse().map_err(|_| "bad ip")?;
    app.links.set_enabled(ip, on);
    links_changed(app);
    Ok(())
}

async fn steam_set(app: Arc<App>, on: bool, force: bool) -> Result<(), String> {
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

/// Startup marks as wall-clock ms since the Unix epoch, so page and app times line up.
fn open_dir(app: &App) {
    let _ = std::fs::create_dir_all(&app.dir);
    let _ = std::process::Command::new("explorer").arg(&app.dir).spawn();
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
    if let Some(t) = app.torrents_now() {
        t.set_links(ips);
    }
    app.http.on_links_changed();
}

/// Shows a message in the bottom bar for 3.5 s.
struct Info {
    ui: slint::Weak<view::AppWindow>,
    timer: slint::Timer,
}

impl Info {
    fn show(&self, msg: impl Into<String>) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.set_info(msg.into().into());
        ui.set_info_on(true);
        let w = self.ui.clone();
        self.timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(3500),
            move || {
                if let Some(ui) = w.upgrade() {
                    ui.set_info_on(false);
                }
            },
        );
    }
}

/// Runs `f` on the UI thread with the window, if it still exists.
fn on_ui(w: &slint::Weak<view::AppWindow>, f: impl FnOnce(view::AppWindow) + Send + 'static) {
    let _ = w.upgrade_in_event_loop(f);
}

/// Puts the frameless window in the middle of the primary screen, like the old Tauri shell did.
/// Must run before `show()`: the backend stores the position and applies it when the window appears.
fn center_window(ui: &view::AppWindow) {
    #[cfg(windows)]
    {
        use slint::{PhysicalPosition, WindowPosition};
        use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
        };
        // Same preferred size as app.slint, scaled by the system DPI.
        const W: f64 = 520.0;
        const H: f64 = 700.0;
        let scale = unsafe { GetDpiForSystem() } as f64 / 96.0;
        let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        let pos =
            PhysicalPosition::new((sw - (W * scale) as i32) / 2, (sh - (H * scale) as i32) / 2);
        ui.window().set_position(WindowPosition::Physical(pos));
    }
    #[cfg(not(windows))]
    let _ = ui;
}

/// A release build has no console and this PC has Windows Error Reporting off, so a panic
/// would vanish without a trace. Append it to the data folder for the next bug report.
fn log_panics() {
    std::panic::set_hook(Box::new(|info| {
        use std::io::Write;
        let dir = app_folder(dirs::data_local_dir().unwrap_or_else(std::env::temp_dir));
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("panic.log"))
        {
            let _ = writeln!(
                f,
                "{:?} pid {}: {}",
                std::time::SystemTime::now(),
                std::process::id(),
                info
            );
        }
    }));
}

/// `<base>\DualDownloader`, or the old `<base>\DualDL` if it already exists, so an upgrade
/// keeps its downloads list, torrents and downloaded files where they were.
fn app_folder(base: PathBuf) -> PathBuf {
    let old = base.join("DualDL");
    if old.is_dir() && !base.join(APP_NAME).exists() {
        old
    } else {
        base.join(APP_NAME)
    }
}

pub const APP_NAME: &str = "DualDownloader";

fn main() {
    log_panics();
    if boost::run_cli_mode() {
        return;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir =
        app_folder(dirs::download_dir().unwrap_or_else(|| dirs::home_dir().unwrap_or_default()));
    let data = app_folder(dirs::data_local_dir().unwrap_or_else(std::env::temp_dir));
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::create_dir_all(&data);
    let door = match single::claim(&data, &args) {
        single::Role::Handed => return,
        single::Role::First(l) => l,
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    let _rt = rt.enter();

    // Native window + CPU renderer: nothing heavy to start, so the first frame is quick.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .expect("UI backend");
    let ui = view::AppWindow::new().expect("window");
    center_window(&ui);
    ui.show().expect("show window");

    let links = Links::default();
    let app = Arc::new(App {
        http: HttpEngine::new(links.clone(), dir.clone(), &data),
        links,
        torrents: tokio::sync::OnceCell::new(),
        data: data.clone(),
        pending: Mutex::new(HashMap::new()),
        next_pending: AtomicU64::new(1),
        dir,
        boost: Boost::default(),
    });
    let dump = args.iter().any(|a| a == "--dump");
    if dump {
        startup_probe(&ui, data.join("startup.txt"));
    }

    let view = Rc::new(RefCell::new(view::View::default()));
    let info = Rc::new(Info {
        ui: ui.as_weak(),
        timer: slint::Timer::default(),
    });
    wire(&ui, &app, &view, &info);

    // Background work: torrent engine, link scan, periodic save.
    {
        let a = app.clone();
        rt.spawn(async move {
            if a.torrents().await.is_ok() {
                links_changed(&a); // hand the current links to the new torrent session
            }
        });
        let a = app.clone();
        rt.spawn(async move {
            loop {
                if a.links.rescan().await {
                    links_changed(&a);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                a.http.save();
            }
        });
        let a = app.clone();
        rt.spawn(async move {
            let mut iv = tokio::time::interval(Duration::from_millis(300));
            loop {
                iv.tick().await;
                a.links.sample_rates();
            }
        });
    }
    handle_args(&app, &args);

    // A second launch hands us its arguments and brings this window forward.
    {
        let (a, w) = (app.clone(), ui.as_weak());
        door.serve(move |args| {
            let a = a.clone();
            on_ui(&w, move |ui| {
                handle_args(&a, &args);
                let _ = ui.show();
                ui.window().set_minimized(false);
                ui.window().with_winit_window(|w| w.focus_window());
            });
        });
    }

    // UI clock: backend state at 10 Hz, animation at ~60 fps.
    let frame = slint::Timer::default();
    {
        let (a, v, w) = (app.clone(), view.clone(), ui.as_weak());
        let state_file = data.join("state.json");
        let mut last = Instant::now();
        let mut last_pull = Instant::now() - Duration::from_secs(1);
        let mut last_dump = Instant::now();
        frame.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(16),
            move || {
                let Some(ui) = w.upgrade() else { return };
                let now = Instant::now();
                let dt = now.duration_since(last).as_secs_f64().min(0.1);
                last = now;
                let mut v = v.borrow_mut();
                if now.duration_since(last_pull) >= Duration::from_millis(100) {
                    last_pull = now;
                    let t = tick(&a);
                    if dump && now.duration_since(last_dump) >= Duration::from_secs(1) {
                        last_dump = now;
                        let _ = std::fs::write(
                            &state_file,
                            serde_json::to_vec_pretty(&t).unwrap_or_default(),
                        );
                    }
                    v.apply(&ui, t);
                }
                v.frame(&ui, dt);
            },
        );
    }

    // Steam keeps using the cache address until it restarts, so never pull the proxy out
    // from under an active Steam download: hide and keep serving until Steam goes quiet.
    {
        let (a, w) = (app.clone(), ui.as_weak());
        let close = move || close_app(&a, &w);
        let c2 = close.clone();
        ui.on_close_app(c2);
        ui.window().on_close_requested(move || {
            close();
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    let _ = slint::run_event_loop_until_quit();
    app.boost.disable();
    app.http.save();
    drop(frame);
}

fn close_app(app: &Arc<App>, w: &slint::Weak<view::AppWindow>) {
    if app.boost.busy() {
        if let Some(ui) = w.upgrade() {
            let _ = ui.hide();
        }
        let a = app.clone();
        tokio::spawn(async move {
            while a.boost.busy() {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            a.boost.disable();
            a.http.save();
            tokio::time::sleep(Duration::from_secs(4)).await; // let the guard clean up
            let _ = slint::invoke_from_event_loop(|| {
                let _ = slint::quit_event_loop();
            });
        });
        return;
    }
    app.boost.disable();
    let _ = slint::quit_event_loop();
}

/// Connect window callbacks to the backend.
fn wire(ui: &view::AppWindow, app: &Arc<App>, view: &Rc<RefCell<view::View>>, info: &Rc<Info>) {
    let submit = {
        let (a, info, w) = (app.clone(), info.clone(), ui.as_weak());
        Rc::new(move |text: String| {
            let text = text.trim().to_string();
            if text.is_empty() {
                return;
            }
            let Some(ui) = w.upgrade() else { return };
            match add_text(&a, &text) {
                Ok(_) => ui.set_input_text("".into()),
                Err(e) => {
                    ui.set_input_error(true);
                    let w2 = w.clone();
                    slint::Timer::single_shot(Duration::from_millis(400), move || {
                        if let Some(ui) = w2.upgrade() {
                            ui.set_input_error(false);
                        }
                    });
                    info.show(e);
                }
            }
        })
    };
    {
        let s = submit.clone();
        ui.on_add(move |t| s(t.to_string()));
    }
    {
        // A paste (text grew by more than one character at once) that looks like a link
        // is submitted right away, like the old page did.
        let s = submit.clone();
        let prev = Rc::new(std::cell::Cell::new(0usize));
        ui.on_input_edited(move |t| {
            let n = t.chars().count();
            let low = t.trim().to_lowercase();
            let linky = low.starts_with("magnet:") || low.contains("://");
            if n > prev.get() + 1 && linky {
                prev.set(0);
                s(t.to_string());
            } else {
                prev.set(n);
            }
        });
    }
    {
        let (a, w) = (app.clone(), ui.as_weak());
        ui.on_act(move |id, action| {
            let (a, w) = (a.clone(), w.clone());
            let (id, action) = (id.to_string(), action.to_string());
            tokio::spawn(async move {
                if let Err(e) = act(a, id, action).await {
                    on_ui(&w, move |ui| ui.invoke_show_error(e.into()));
                }
            });
        });
    }
    {
        let info = info.clone();
        ui.on_show_error(move |e| info.show(e.to_string()));
    }
    {
        let (a, info) = (app.clone(), info.clone());
        ui.on_set_link(move |ip, on| {
            if let Err(e) = set_link(&a, &ip, on) {
                info.show(e);
            }
        });
    }
    {
        let steam = {
            let (a, v, w) = (app.clone(), view.clone(), ui.as_weak());
            Rc::new(move |on: bool, force: bool| {
                v.borrow_mut().steam_wait = true;
                if let Some(ui) = w.upgrade() {
                    ui.set_steam_wait(true);
                }
                let (a, w) = (a.clone(), w.clone());
                tokio::spawn(async move {
                    let r = steam_set(a, on, force).await;
                    on_ui(&w, move |ui| {
                        ui.set_steam_wait(false);
                        ui.invoke_steam_done(r.err().unwrap_or_default().into());
                    });
                });
            })
        };
        let v = view.clone();
        let info2 = info.clone();
        ui.on_steam_done(move |err| {
            v.borrow_mut().steam_wait = false;
            if err == "busy" {
                if let Some(ui) = info2.ui.upgrade() {
                    ui.set_dialog_on(true);
                }
            } else if !err.is_empty() {
                info2.show(err.to_string());
            }
        });
        let (s1, s2) = (steam.clone(), steam);
        let a = app.clone();
        ui.on_steam_toggle(move || {
            let on = a.boost.view().on;
            s1(!on, false)
        });
        ui.on_steam_force_off(move || s2(false, true));
    }
    {
        let (a, info) = (app.clone(), info.clone());
        ui.on_steam_fix(move || {
            if let Err(e) = a.boost.fix_stale() {
                info.show(e);
            }
        });
    }
    {
        let a = app.clone();
        ui.on_open_dir(move || open_dir(&a));
    }
    {
        let w = ui.as_weak();
        ui.on_minimize(move || {
            if let Some(ui) = w.upgrade() {
                ui.window().set_minimized(true);
            }
        });
    }
    {
        let w = ui.as_weak();
        ui.on_drag(move || {
            if let Some(ui) = w.upgrade() {
                ui.window().with_winit_window(|w| {
                    let _ = w.drag_window();
                });
            }
        });
    }
    {
        // .torrent files dropped from Explorer.
        use slint::winit_030::winit::event::WindowEvent as WE;
        let (a, info) = (app.clone(), info.clone());
        let w = ui.as_weak();
        ui.window().on_winit_window_event(move |_, ev| {
            let ui = w.upgrade();
            match ev {
                WE::HoveredFile(_) => {
                    if let Some(ui) = &ui {
                        ui.set_drop_on(true);
                    }
                }
                WE::HoveredFileCancelled => {
                    if let Some(ui) = &ui {
                        ui.set_drop_on(false);
                    }
                }
                WE::DroppedFile(p) => {
                    if let Some(ui) = &ui {
                        ui.set_drop_on(false);
                    }
                    if let Err(e) = add_file(&a, &p.to_string_lossy()) {
                        info.show(e);
                    }
                }
                _ => {}
            }
            slint::winit_030::EventResult::Propagate
        });
    }
}

/// With `--dump`: write launch-to-first-paint time (ms since the process was created) to
/// startup.txt, for launch-speed tests. Polls until the OS window is visible and fully painted.
fn startup_probe(ui: &view::AppWindow, out: PathBuf) {
    #[cfg(windows)]
    {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows_sys::Win32::Graphics::Gdi::GetUpdateRect;
        use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        let w = ui.as_weak();
        let t = Rc::new(slint::Timer::default());
        let t2 = t.clone();
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(1),
            move || {
                let Some(ui) = w.upgrade() else { return };
                let hwnd = ui.window().with_winit_window(|win| {
                    match win.window_handle().map(|h| h.as_raw()) {
                        Ok(RawWindowHandle::Win32(h)) => {
                            Some(h.hwnd.get() as *mut std::ffi::c_void)
                        }
                        _ => None,
                    }
                });
                let Some(Some(h)) = hwnd else { return };
                let painted = unsafe {
                    IsWindowVisible(h) != 0 && GetUpdateRect(h, std::ptr::null_mut(), 0) == 0
                };
                if painted {
                    let _ = std::fs::write(
                        &out,
                        format!("first_frame_ms {:.0}\n", since_process_start_ms()),
                    );
                    t2.stop();
                }
            },
        );
        std::mem::forget(t);
    }
    #[cfg(not(windows))]
    let _ = (ui, out);
}

#[cfg(windows)]
fn since_process_start_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let ft = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
    unsafe {
        let z = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut c, mut e, mut k, mut u, mut now) = (z, z, z, z, z);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        GetSystemTimePreciseAsFileTime(&mut now);
        ft(now).saturating_sub(ft(c)) as f64 / 10_000.0
    }
}

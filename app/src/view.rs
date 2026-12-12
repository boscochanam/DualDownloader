//! Turns backend state (`Tick`) into what the Slint window shows. Port of the old page's
//! render functions: formatting, link colours, eased numbers and the merging ribbons.
use crate::{JobView, LinkView, Tick};
use slint::{Color, Model, ModelRc, SharedString, VecModel};
use std::collections::HashMap;
use std::rc::Rc;

slint::include_modules!();

pub const MB: f64 = 1048576.0;
const PAL: [u32; 4] = [0x60cdff, 0xffb454, 0xc3a6ff, 0x6ee7b7];

fn rgb(hex: u32) -> Color {
    Color::from_rgb_u8((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub fn bytes(b: u64) -> String {
    if b < 1024 {
        return format!("{b} B");
    }
    let u = ["KB", "MB", "GB", "TB"];
    let mut v = b as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < 3 {
        v /= 1024.0;
        i += 1;
    }
    let n = if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    };
    format!("{n} {}", u[i])
}

pub fn rate(r: f64) -> String {
    if r < MB {
        format!("{:.0} KB/s", r / 1024.0)
    } else if r >= 100.0 * MB {
        format!("{:.0} MB/s", r / MB)
    } else {
        format!("{:.1} MB/s", r / MB)
    }
}

pub fn dur(s: f64) -> String {
    if !s.is_finite() || s < 0.0 {
        return String::new();
    }
    let s = s.round() as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {} s", s / 60, s % 60)
    } else {
        format!("{} h {} min", s / 3600, s % 3600 / 60)
    }
}

pub fn meta(j: &JobView) -> String {
    match j.status {
        "error" => j.error.clone().unwrap_or_else(|| "Failed".into()),
        "probing" if j.kind == "torrent" => "Finding peers…".into(),
        "probing" => "Connecting…".into(),
        "done" => format!(
            "{} · finished in {}",
            bytes(j.total),
            Some(dur(j.secs))
                .filter(|s| !s.is_empty())
                .unwrap_or("0 s".into())
        ),
        _ => {
            let tot = if j.total > 0 {
                bytes(j.total)
            } else {
                "?".into()
            };
            if j.status == "paused" {
                return format!("Paused · {} of {tot}", bytes(j.done));
            }
            let mut s = format!("{} of {tot} · {}", bytes(j.done), rate(j.speed));
            if j.total > 0 && j.speed > 1024.0 {
                s += &format!(
                    " · {} left",
                    dur(j.total.saturating_sub(j.done) as f64 / j.speed)
                );
            }
            s
        }
    }
}

pub fn ext(j: &JobView) -> String {
    if j.kind == "torrent" {
        return "TOR".into();
    }
    j.name
        .rsplit_once('.')
        .map(|(_, e)| e.to_uppercase())
        .filter(|e| (1..=4).contains(&e.len()) && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "FILE".into())
}

fn acts(j: &JobView) -> Vec<SharedString> {
    let mut a: Vec<&str> = Vec::new();
    // A pending item has not started yet, so there is nothing to pause; the row is a
    // placeholder until the magnet/.torrent probe returns.
    if !j.id.starts_with('p') {
        match j.status {
            "active" | "probing" => a.push("pause"),
            "paused" | "error" => a.push("resume"),
            _ => {}
        }
        a.push("open");
    }
    a.push("remove");
    a.into_iter().map(Into::into).collect()
}

/// Flow dashes along a ribbon: dash length and period in px.
const DASH: f64 = 16.0;
const GAP: f64 = 56.0;
const PERIOD: f64 = DASH + GAP;

/// Cubic ribbon from drawRibbons(): flat, S-curve, flat.
struct Curve {
    x1: f64,
    x2: f64,
    x3: f64,
    ys: f64,
    ye: f64,
}

impl Curve {
    fn cmd(&self) -> String {
        let m = (self.x1 + self.x2) / 2.0;
        format!(
            "M0 {ys:.2} H{x1:.2} C{m:.2} {ys:.2} {m:.2} {ye:.2} {x2:.2} {ye:.2} H{x3:.2}",
            ys = self.ys,
            ye = self.ye,
            x1 = self.x1,
            x2 = self.x2,
            x3 = self.x3
        )
    }
    fn at(&self, t: f64) -> (f64, f64) {
        let m = (self.x1 + self.x2) / 2.0;
        if t < 1.0 / 3.0 {
            (self.x1 * t * 3.0, self.ys)
        } else if t < 2.0 / 3.0 {
            let u = (t - 1.0 / 3.0) * 3.0;
            let v = 1.0 - u;
            let x = v * v * v * self.x1
                + 3.0 * v * v * u * m
                + 3.0 * v * u * u * m
                + u * u * u * self.x2;
            let y =
                (v * v * v + 3.0 * v * v * u) * self.ys + (3.0 * v * u * u + u * u * u) * self.ye;
            (x, y)
        } else {
            let u = (t - 2.0 / 3.0) * 3.0;
            (self.x2 + (self.x3 - self.x2) * u, self.ye)
        }
    }
}

/// A ribbon sampled by arc length, so each frame can place a handful of dashes without
/// resampling the whole curve and rebuilding a 20 KB path string (that capped the flow
/// at 30 fps and made it stutter).
struct Arc {
    pts: Vec<(f64, f64)>,
    cum: Vec<f64>,
    total: f64,
}

impl Arc {
    fn new(c: &Curve) -> Self {
        const N: usize = 160;
        let mut pts = Vec::with_capacity(N + 1);
        let mut cum = Vec::with_capacity(N + 1);
        let mut prev = c.at(0.0);
        pts.push(prev);
        cum.push(0.0);
        for i in 1..=N {
            let p = c.at(i as f64 / N as f64);
            let s = ((p.0 - prev.0).powi(2) + (p.1 - prev.1).powi(2)).sqrt();
            cum.push(cum[i - 1] + s);
            pts.push(p);
            prev = p;
        }
        let total = *cum.last().unwrap_or(&0.0);
        Self { pts, cum, total }
    }

    fn at(&self, s: f64) -> (f64, f64) {
        if s <= 0.0 {
            return self.pts[0];
        }
        if s >= self.total {
            return self.pts[self.pts.len() - 1];
        }
        let i = self
            .cum
            .partition_point(|&v| v < s)
            .clamp(1, self.pts.len() - 1);
        let (a, b) = (self.cum[i - 1], self.cum[i]);
        let u = if b > a { (s - a) / (b - a) } else { 0.0 };
        let (p, q) = (self.pts[i - 1], self.pts[i]);
        (p.0 + (q.0 - p.0) * u, p.1 + (q.1 - p.1) * u)
    }

    /// Dashes spaced PERIOD apart, `offset` px along the path. Three points per dash follow
    /// the curve; the dash that enters from x<0 is clipped instead of popping at the edge.
    fn flow(&self, offset: f64) -> String {
        let mut out = String::new();
        let mut k = (-offset / PERIOD).floor() as i64 - 1;
        loop {
            let s0 = offset + k as f64 * PERIOD;
            if s0 >= self.total {
                break;
            }
            let s1 = (s0 + DASH).min(self.total);
            let a = s0.max(0.0);
            if s1 > a + 0.5 {
                let (x0, y0) = self.at(a);
                let (x1, y1) = self.at((a + s1) / 2.0);
                let (x2, y2) = self.at(s1);
                out += &format!("M{x0:.1} {y0:.1} L{x1:.1} {y1:.1} L{x2:.1} {y2:.1} ");
            }
            k += 1;
        }
        out
    }
}

/// Frame-rate independent easing toward a target (tau = time to cover ~63% of the gap).
fn ease(v: &mut f64, target: f64, dt: f64, tau: f64) {
    *v += (target - *v) * (1.0 - (-dt / tau).exp());
    if (target - *v).abs() < 0.0005 {
        *v = target;
    }
}

/// UI-thread view state: what is currently shown, eased toward the latest backend values.
#[derive(Default)]
pub struct View {
    pub tick: Option<Tick>,
    pub steam_wait: bool,
    colors: HashMap<String, u32>,
    shown_total: f64,
    shown: HashMap<String, f64>,
    disp: HashMap<String, f64>,
    /// Per-link dash offset along its ribbon, so a changing rate never makes the flow jump.
    flow: HashMap<String, f64>,
    /// Time since the download rows were last rebuilt (they refresh at ~30 Hz).
    job_acc: f64,
    links: Option<Rc<VecModel<LinkV>>>,
    jobs: Option<Rc<VecModel<JobV>>>,
    ribs: Option<Rc<VecModel<Rib>>>,
    labels: Option<Rc<VecModel<RibLabel>>>,
    /// One parts/acts model per job id, reused across frames: replacing them would rebuild
    /// the row's inner components (and kill their hover state) 30 times a second.
    rows: HashMap<String, RowModels>,
}

#[derive(Default)]
struct RowModels {
    parts: Rc<VecModel<Part>>,
    acts: Rc<VecModel<SharedString>>,
}

impl View {
    fn color(&mut self, ip: &str, phone: bool) -> u32 {
        if let Some(c) = self.colors.get(ip) {
            return *c;
        }
        let used: Vec<u32> = self.colors.values().copied().collect();
        let pref = if phone { PAL[1] } else { PAL[0] };
        let c = if !used.contains(&pref) {
            pref
        } else {
            PAL.iter()
                .copied()
                .find(|c| !used.contains(c))
                .unwrap_or(PAL[3])
        };
        self.colors.insert(ip.to_string(), c);
        c
    }

    /// Push the latest backend state into the window (lists, texts). Cheap; called at 10 Hz.
    pub fn apply(&mut self, ui: &AppWindow, t: Tick) {
        let links: Vec<LinkV> = t
            .links
            .iter()
            .map(|l| LinkV {
                ip: l.ip.clone().into(),
                name: if l.phone {
                    "Phone (USB tethering)".into()
                } else {
                    l.name.clone().into()
                },
                cap: format!("{}{}", if l.phone { "5G · " } else { "" }, l.ip).into(),
                color: rgb(self.color(&l.ip, l.phone)),
                on: l.enabled,
                kind: link_kind(l).into(),
            })
            .collect();
        sync(&mut self.links, links, |m| ui.set_links(m));

        let s = &t.steam;
        ui.set_steam_on(s.on);
        ui.set_steam_wait(self.steam_wait);
        ui.set_steam_stale(s.stale);
        ui.set_steam_text(
            if self.steam_wait {
                "Waiting for admin approval…".to_string()
            } else if s.stale {
                "A leftover setting can stall Steam downloads. Fix removes it.".into()
            } else if s.on {
                if s.bytes > 0 {
                    format!(
                        "On · {} boosted · restart Steam if it was already downloading",
                        bytes(s.bytes)
                    )
                } else {
                    "On · new Steam downloads use every connection".into()
                }
            } else if let Some(e) = &s.error {
                e.clone()
            } else {
                "Uses every connection for Steam. Asks for admin once.".into()
            }
            .into(),
        );
        let live: Vec<&str> = t.jobs.iter().map(|j| j.id.as_str()).collect();
        self.shown.retain(|k, _| live.contains(&k.as_str()));
        self.tick = Some(t);
    }

    /// One animation frame (~60 fps): eased headline and flowing ribbons every frame;
    /// the download rows refresh at ~30 fps, since their text (not motion) changes.
    pub fn frame(&mut self, ui: &AppWindow, dt: f64) {
        let Some(t) = self.tick.take() else { return };
        let on: Vec<&LinkView> = t.links.iter().filter(|l| l.enabled).collect();
        let st = {
            let total: f64 = on.iter().map(|l| l.rate).sum();
            ease(&mut self.shown_total, total, dt, 0.12);
            self.shown_total
        };
        let mbs = st / MB;
        ui.set_big(
            if st < 10240.0 {
                "0".into()
            } else if mbs >= 100.0 {
                format!("{mbs:.0}")
            } else if mbs >= 1.0 {
                format!("{mbs:.1}")
            } else {
                format!("{:.0}", st / 1024.0)
            }
            .into(),
        );
        ui.set_unit(
            if mbs >= 1.0 || st < 10240.0 {
                "MB/s"
            } else {
                "KB/s"
            }
            .into(),
        );
        let act = t.jobs.iter().filter(|j| j.status == "active").count();
        let boosted = t.steam.busy;
        ui.set_sub(
            if act > 0 {
                format!(
                    "Downloading {act} file{}{}",
                    if act > 1 { "s" } else { "" },
                    if boosted { " · Steam boosted" } else { "" }
                )
            } else if boosted {
                "Steam download boosted".into()
            } else if on.is_empty() {
                "No connections".into()
            } else {
                "Idle".into()
            }
            .into(),
        );

        self.job_acc += dt;
        if self.job_acc >= 0.032 {
            let jdt = self.job_acc;
            self.job_acc = 0.0;
            self.rows.retain(|id, _| t.jobs.iter().any(|j| &j.id == id));
            let mut jobs: Vec<JobV> = Vec::with_capacity(t.jobs.len());
            for j in &t.jobs {
                let p = if j.status == "done" {
                    1.0
                } else if j.total > 0 {
                    j.done as f64 / j.total as f64
                } else {
                    0.0
                };
                let sh = self.shown.entry(j.id.clone()).or_insert(p);
                ease(sh, p, jdt, 0.08);
                let shown = *sh;
                let live: Vec<_> = j.shares.iter().filter(|s| s.bytes > 0).collect();
                let sum: u64 = live.iter().map(|s| s.bytes).sum();
                let parts: Vec<Part> = if live.is_empty() {
                    vec![Part {
                        color: rgb(PAL[0]),
                        frac: shown as f32,
                    }]
                } else {
                    live.iter()
                        .map(|s| Part {
                            color: rgb(self.colors.get(&s.ip).copied().unwrap_or(PAL[0])),
                            frac: (shown * s.bytes as f64 / sum as f64) as f32,
                        })
                        .collect()
                };
                let row = self.rows.entry(j.id.clone()).or_default();
                update_rows(&row.parts, parts);
                update_rows(&row.acts, acts(j));
                jobs.push(JobV {
                    id: j.id.clone().into(),
                    ext: ext(j).into(),
                    name: j.name.clone().into(),
                    meta: meta(j).into(),
                    right: match j.status {
                        "done" => "".into(),
                        "probing" => "".into(),
                        _ if j.total == 0 => "".into(),
                        _ => format!("{}%", (shown * 100.0).floor()).into(),
                    },
                    status: j.status.into(),
                    parts: ModelRc::from(row.parts.clone()),
                    acts: ModelRc::from(row.acts.clone()),
                });
            }
            let m = self.jobs.get_or_insert_with(|| {
                let m = Rc::new(VecModel::default());
                ui.set_jobs(ModelRc::from(m.clone()));
                m
            });
            update_keyed(m, jobs, |j| j.id.clone());
        }

        self.ribbons(ui, &t, dt);
        self.tick = Some(t);
    }

    fn ribbons(&mut self, ui: &AppWindow, t: &Tick, dt: f64) {
        let w = (ui.get_rib_width() as f64).max(100.0);
        if t.links.is_empty() {
            self.set_ribbons(ui, vec![], vec![]);
            return;
        }
        let (hh, max_t, min_t) = (96.0, 16.0, 3.0);
        let peak = t
            .links
            .iter()
            .map(|l| if l.enabled { l.rate } else { 0.0 })
            .fold(MB * 4.0, f64::max);
        let n = t.links.len();
        let (top, bottom) = (18.0 + max_t / 2.0 + 4.0, hh - 18.0 - max_t / 2.0);
        let mut parts = vec![];
        for l in &t.links {
            let tgt = if l.enabled { l.rate } else { 0.0 };
            let d = self.disp.entry(l.ip.clone()).or_insert(tgt);
            ease(d, tgt, dt, 0.15);
            let th = if l.enabled {
                (*d / peak * max_t).clamp(min_t, max_t)
            } else {
                1.5
            };
            parts.push((l, th, *d));
        }
        let band: f64 = parts.iter().map(|p| p.1).sum();
        let mut y = hh / 2.0 - band / 2.0;
        let (mut ribs, mut labels) = (vec![], vec![]);
        for (i, (l, th, d)) in parts.into_iter().enumerate() {
            let ys = if n == 1 {
                hh / 2.0
            } else {
                top + (bottom - top) * (i as f64 / (n - 1) as f64)
            };
            let ye = y + th / 2.0;
            y += th;
            let c = Curve {
                x1: w * 0.18,
                x2: w * 0.62,
                x3: w,
                ys,
                ye,
            };
            let hl = if l.enabled && d > 50.0 * 1024.0 {
                // Integrate the offset instead of computing phase*rate: a changing rate used
                // to teleport the dashes. Baseline flow speed keeps a slow link alive.
                let speed = 100.0 + (d / MB * 22.0).min(480.0);
                let off = self.flow.entry(l.ip.clone()).or_insert(0.0);
                *off = (*off + speed * dt).rem_euclid(PERIOD);
                Arc::new(&c).flow(*off)
            } else {
                String::new()
            };
            ribs.push(Rib {
                cmd: c.cmd().into(),
                width: th as f32,
                color: rgb(self.color(&l.ip, l.phone)),
                opacity: if l.enabled { 1.0 } else { 0.25 },
                hl: hl.into(),
                hl_width: (th * 0.26).max(1.5) as f32,
            });
            let rest = if l.phone {
                "Phone · 5G".to_string()
            } else if l.label == "LAN" {
                "Ethernet".into()
            } else {
                l.label.clone()
            };
            let bold = if l.enabled {
                rate(l.rate)
            } else {
                "Off".into()
            };
            // SVG text y is the baseline; Slint places text by its top (Segoe UI ascent 2210/2048 em).
            let (x, base, size) = if n <= 2 {
                let base = if i == 0 {
                    if n == 1 {
                        hh / 2.0 - max_t / 2.0 - 6.0
                    } else {
                        ys - max_t / 2.0 - 6.0
                    }
                } else {
                    ys + max_t / 2.0 + 15.0
                };
                (0.0, base, 13.0)
            } else {
                (w * 0.66, 12.0 + i as f64 * 15.0, 11.0)
            };
            labels.push(RibLabel {
                x: x as f32,
                top: (base - size * 2210.0 / 2048.0) as f32,
                size: size as f32,
                bold: bold.into(),
                rest: rest.into(),
            });
        }
        self.set_ribbons(ui, ribs, labels);
    }

    /// Hand Slint the ribbons through one stable model: the path items stay alive and only
    /// their commands change, instead of the repeater rebuilding them 60 times a second.
    fn set_ribbons(&mut self, ui: &AppWindow, ribs: Vec<Rib>, labels: Vec<RibLabel>) {
        sync(&mut self.ribs, ribs, |m| ui.set_ribbons(m));
        sync(&mut self.labels, labels, |m| ui.set_rib_labels(m));
    }
}

fn link_kind(l: &LinkView) -> &'static str {
    let low = l.label.to_lowercase();
    if l.phone {
        "phone"
    } else if low.contains("wi-fi") || low.contains("wifi") {
        "wifi"
    } else {
        "lan"
    }
}

/// Keep one model per list and only touch rows that changed, so Slint redraws the minimum.
fn sync<T: Clone + PartialEq + 'static>(
    slot: &mut Option<Rc<VecModel<T>>>,
    rows: Vec<T>,
    install: impl FnOnce(ModelRc<T>),
) {
    let m = slot.get_or_insert_with(|| {
        let m = Rc::new(VecModel::default());
        install(ModelRc::from(m.clone()));
        m
    });
    update_rows(m, rows);
}

/// Writes changed rows into an existing model, in place: the model pointer stays the same,
/// so repeaters bound to it (the split progress bar, the action buttons) are not rebuilt.
fn update_rows<T: Clone + PartialEq + 'static>(m: &Rc<VecModel<T>>, rows: Vec<T>) {
    if m.row_count() != rows.len() {
        m.set_vec(rows);
        return;
    }
    for (i, r) in rows.into_iter().enumerate() {
        if m.row_data(i).as_ref() != Some(&r) {
            m.set_row_data(i, r);
        }
    }
}

/// Like `update_rows`, but matches rows by key: a removed or added download only removes or
/// inserts that one row. Replacing the whole list rebuilt every row and scrolled to the top.
fn update_keyed<T: Clone + PartialEq + 'static, K: PartialEq>(
    m: &Rc<VecModel<T>>,
    rows: Vec<T>,
    key: impl Fn(&T) -> K,
) {
    let mut i = 0;
    while i < rows.len() {
        let want = key(&rows[i]);
        match m.row_data(i) {
            Some(cur) if key(&cur) == want => {
                if cur != rows[i] {
                    m.set_row_data(i, rows[i].clone());
                }
                i += 1;
            }
            Some(cur) if !rows[i..].iter().any(|r| key(r) == key(&cur)) => {
                m.remove(i); // this row is gone
            }
            _ => {
                m.insert(i, rows[i].clone()); // new row (or moved): put it here
                i += 1;
            }
        }
    }
    while m.row_count() > rows.len() {
        m.remove(rows.len());
    }
}

//! Segmented HTTP(S) downloader that spreads connections over every enabled link.
//!
//! A file starts as one segment. Idle workers split the largest busy segment in half and take
//! the back half, so a faster link naturally ends up pulling more bytes.
use crate::links::Links;
use anyhow::{bail, Context, Result};
use futures::StreamExt;
use parking_lot::Mutex;
use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, RANGE};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::*};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const MIN_SPLIT: u64 = 1 << 20;
const PER_LINK: usize = 8;
const UNKNOWN: u64 = u64::MAX;

pub struct Seg {
    pos: AtomicU64,
    end: AtomicU64,
    busy: AtomicBool,
}
impl Seg {
    fn new(pos: u64, end: u64, busy: bool) -> Arc<Self> {
        Arc::new(Seg {
            pos: AtomicU64::new(pos),
            end: AtomicU64::new(end),
            busy: AtomicBool::new(busy),
        })
    }
    fn rem(&self) -> u64 {
        self.end
            .load(Acquire)
            .saturating_sub(self.pos.load(Acquire))
    }
}

#[derive(Clone, PartialEq)]
pub enum Status {
    Probing,
    Active,
    Paused,
    Done,
    Error(String),
}

pub struct HttpJob {
    pub id: u64,
    pub url: String,
    pub name: Mutex<String>,
    pub path: Mutex<PathBuf>,
    pub total: AtomicU64,
    ranges: AtomicBool,
    probed: AtomicBool,
    segs: Mutex<Vec<Arc<Seg>>>,
    pub status: Mutex<Status>,
    pub link_bytes: Mutex<HashMap<Ipv4Addr, Arc<AtomicU64>>>,
    workers: Mutex<HashMap<Ipv4Addr, usize>>,
    live_workers: AtomicUsize,
    cancel: Mutex<CancellationToken>,
    file: Mutex<Option<Arc<File>>>,
    last_err: Mutex<Option<String>>,
    pub speed: Mutex<(u64, Instant, f64)>,
    pub elapsed: Mutex<(Option<Instant>, f64)>,
}

impl HttpJob {
    fn new(id: u64, url: String) -> Arc<Self> {
        Arc::new(HttpJob {
            id,
            name: Mutex::new(guess_name(&url)),
            url,
            path: Mutex::new(PathBuf::new()),
            total: AtomicU64::new(0),
            ranges: AtomicBool::new(false),
            probed: AtomicBool::new(false),
            segs: Mutex::new(Vec::new()),
            status: Mutex::new(Status::Probing),
            link_bytes: Mutex::new(HashMap::new()),
            workers: Mutex::new(HashMap::new()),
            live_workers: AtomicUsize::new(0),
            cancel: Mutex::new(CancellationToken::new()),
            file: Mutex::new(None),
            last_err: Mutex::new(None),
            speed: Mutex::new((0, Instant::now(), 0.0)),
            elapsed: Mutex::new((None, 0.0)),
        })
    }

    pub fn done(&self) -> u64 {
        if *self.status.lock() == Status::Done {
            return self.total.load(Acquire);
        }
        let segs = self.segs.lock();
        let total = self.total.load(Acquire);
        if total == 0 || segs.iter().any(|s| s.end.load(Acquire) == UNKNOWN) {
            return segs.first().map(|s| s.pos.load(Acquire)).unwrap_or(0);
        }
        let rem: u64 = segs.iter().map(|s| s.rem()).sum();
        total.saturating_sub(rem)
    }

    pub fn secs(&self) -> f64 {
        let e = self.elapsed.lock();
        e.1 + e.0.map(|t| t.elapsed().as_secs_f64()).unwrap_or(0.0)
    }

    fn run_clock(&self, on: bool) {
        let mut e = self.elapsed.lock();
        match (on, e.0) {
            (true, None) => e.0 = Some(Instant::now()),
            (false, Some(t)) => {
                e.1 += t.elapsed().as_secs_f64();
                e.0 = None
            }
            _ => {}
        }
    }

    fn counter(&self, ip: Ipv4Addr) -> Arc<AtomicU64> {
        self.link_bytes.lock().entry(ip).or_default().clone()
    }

    fn claim(&self) -> Option<Arc<Seg>> {
        let mut segs = self.segs.lock();
        segs.retain(|s| s.rem() > 0 || s.busy.load(Acquire));
        if let Some(s) = segs.iter().find(|s| !s.busy.load(Acquire) && s.rem() > 0) {
            s.busy.store(true, Release);
            return Some(s.clone());
        }
        if !self.ranges.load(Acquire) {
            return None;
        }
        let best = segs
            .iter()
            .filter(|s| s.end.load(Acquire) != UNKNOWN)
            .max_by_key(|s| s.rem())?
            .clone();
        if best.rem() < 2 * MIN_SPLIT {
            return None;
        }
        let pos = best.pos.load(Acquire);
        let end = best.end.load(Acquire);
        let mid = pos + (end - pos) / 2;
        best.end.store(mid, Release);
        let s = Seg::new(mid, end, true);
        segs.push(s.clone());
        Some(s)
    }
}

#[derive(Serialize, Deserialize)]
struct Saved {
    id: u64,
    url: String,
    name: String,
    path: PathBuf,
    total: u64,
    ranges: bool,
    probed: bool,
    segs: Vec<(u64, u64)>,
    state: String,
    secs: f64,
}

pub struct HttpEngine {
    pub jobs: Mutex<Vec<Arc<HttpJob>>>,
    clients: Mutex<HashMap<Option<Ipv4Addr>, reqwest::Client>>,
    links: Links,
    dir: PathBuf,
    save_file: PathBuf,
    next_id: AtomicU64,
}

impl HttpEngine {
    pub fn new(links: Links, dir: PathBuf, data: &Path) -> Arc<Self> {
        let eng = Arc::new(HttpEngine {
            jobs: Mutex::new(Vec::new()),
            clients: Mutex::new(HashMap::new()),
            links,
            dir,
            save_file: data.join("http_jobs.json"),
            next_id: AtomicU64::new(1),
        });
        eng.load();
        eng
    }

    fn client(&self, ip: Option<Ipv4Addr>) -> reqwest::Client {
        self.clients
            .lock()
            .entry(ip)
            .or_insert_with(|| {
                let mut b = reqwest::Client::builder()
                    .http1_only()
                    .connect_timeout(Duration::from_secs(10))
                    .pool_max_idle_per_host(PER_LINK * 2)
                    .tcp_nodelay(true)
                    .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) DualDownloader/1.0");
                if let Some(ip) = ip {
                    b = b.local_address(IpAddr::V4(ip));
                }
                b.build().expect("http client")
            })
            .clone()
    }

    pub fn add(self: &Arc<Self>, url: String) -> u64 {
        let id = self.next_id.fetch_add(1, AcqRel);
        let job = HttpJob::new(id, url);
        self.jobs.lock().insert(0, job.clone());
        self.clone().start(job);
        id
    }

    pub fn get(&self, id: u64) -> Option<Arc<HttpJob>> {
        self.jobs.lock().iter().find(|j| j.id == id).cloned()
    }

    fn start(self: Arc<Self>, job: Arc<HttpJob>) {
        tokio::spawn(async move {
            if let Err(e) = self.clone().begin(job.clone()).await {
                *job.status.lock() = Status::Error(short_err(&e));
                job.run_clock(false);
            }
        });
    }

    async fn begin(self: Arc<Self>, job: Arc<HttpJob>) -> Result<()> {
        if !job.probed.load(Acquire) {
            *job.status.lock() = Status::Probing;
            let ip = self.links.enabled_ips().first().copied();
            let (total, ranges, name) = probe(&self.client(ip), &job.url).await?;
            let path = unique_path(&self.dir, &name);
            *job.name.lock() = path.file_name().unwrap().to_string_lossy().into_owned();
            *job.path.lock() = path;
            job.total.store(total.unwrap_or(0), Release);
            job.ranges.store(ranges && total.is_some(), Release);
            *job.segs.lock() = vec![Seg::new(0, total.unwrap_or(UNKNOWN), false)];
            job.probed.store(true, Release);
        }
        let part = part_path(&job.path.lock());
        std::fs::create_dir_all(&self.dir)?;
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&part)
            .with_context(|| format!("can't write {}", part.display()))?;
        let total = job.total.load(Acquire);
        if total > 0 && f.metadata()?.len() != total {
            f.set_len(total)?;
        }
        *job.file.lock() = Some(Arc::new(f));
        *job.last_err.lock() = None;
        *job.cancel.lock() = CancellationToken::new();
        *job.status.lock() = Status::Active;
        job.run_clock(true);
        if job.done() >= total && total > 0 {
            self.finish(&job);
            return Ok(());
        }
        self.ensure_workers(&job);
        Ok(())
    }

    /// Top up workers for every enabled link (also used when a link appears mid-download).
    pub fn ensure_workers(self: &Arc<Self>, job: &Arc<HttpJob>) {
        if *job.status.lock() != Status::Active {
            return;
        }
        let mut ips = self.links.enabled_ips();
        let ranged = job.ranges.load(Acquire);
        if ips.is_empty() && self.links.snapshot().is_empty() {
            // nothing detected yet: let the OS pick a route
            ips.push(Ipv4Addr::UNSPECIFIED);
        }
        let token = job.cancel.lock().clone();
        for ip in ips {
            let want = if ranged {
                PER_LINK
            } else if job.live_workers.load(Acquire) == 0 {
                1
            } else {
                0
            };
            let mut w = job.workers.lock();
            let have = *w.get(&ip).unwrap_or(&0);
            for _ in have..want.max(have) {
                *w.entry(ip).or_default() += 1;
                job.live_workers.fetch_add(1, AcqRel);
                let (eng, job, token) = (self.clone(), job.clone(), token.clone());
                let client = self.client(if ip.is_unspecified() { None } else { Some(ip) });
                tokio::spawn(async move { eng.worker(job, ip, client, token).await });
            }
            if !ranged {
                break;
            }
        }
    }

    async fn worker(
        self: Arc<Self>,
        job: Arc<HttpJob>,
        ip: Ipv4Addr,
        client: reqwest::Client,
        token: CancellationToken,
    ) {
        let mut fails = 0u32;
        let counter = job.counter(ip);
        loop {
            if token.is_cancelled() {
                break;
            }
            if !ip.is_unspecified() && !self.links.enabled_ips().contains(&ip) {
                break;
            }
            let Some(seg) = job.claim() else { break };
            let r = fetch(&job, &seg, &client, &counter, &token).await;
            seg.busy.store(false, Release);
            match r {
                Ok(()) => fails = 0,
                Err(e) => {
                    fails += 1;
                    *job.last_err.lock() = Some(short_err(&e));
                    if fails >= 6 {
                        break;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(400 * fails as u64)) => {}
                        _ = token.cancelled() => break,
                    }
                }
            }
        }
        *job.workers.lock().entry(ip).or_default() -= 1;
        if job.live_workers.fetch_sub(1, AcqRel) == 1 {
            self.on_idle(&job);
        }
    }

    fn on_idle(self: &Arc<Self>, job: &Arc<HttpJob>) {
        if *job.status.lock() != Status::Active {
            return;
        }
        let segs_left = job.segs.lock().iter().any(|s| s.rem() > 0);
        if !segs_left {
            self.finish(job);
        } else if job.cancel.lock().is_cancelled() {
        } else if self.links.enabled_ips().is_empty() && job.last_err.lock().is_none() {
            // no links: wait for one; tick() will call ensure_workers again
        } else {
            let msg = job
                .last_err
                .lock()
                .clone()
                .unwrap_or_else(|| "connection lost".into());
            *job.status.lock() = Status::Error(msg);
            job.run_clock(false);
        }
    }

    fn finish(&self, job: &Arc<HttpJob>) {
        job.file.lock().take();
        let path = job.path.lock().clone();
        let part = part_path(&path);
        let fin = if path.exists() {
            unique_path(&self.dir, &job.name.lock())
        } else {
            path
        };
        if let Err(e) = std::fs::rename(&part, &fin) {
            *job.status.lock() = Status::Error(format!("rename failed: {e}"));
            return;
        }
        if let Some(s) = job.segs.lock().first() {
            if job.total.load(Acquire) == 0 {
                job.total.store(s.pos.load(Acquire), Release);
            }
        }
        *job.name.lock() = fin.file_name().unwrap().to_string_lossy().into_owned();
        *job.path.lock() = fin;
        job.run_clock(false);
        *job.status.lock() = Status::Done;
    }

    pub fn pause(&self, job: &Arc<HttpJob>) {
        let mut st = job.status.lock();
        if matches!(*st, Status::Active | Status::Probing) {
            *st = Status::Paused;
            job.cancel.lock().cancel();
            job.run_clock(false);
        }
    }

    pub fn resume(self: &Arc<Self>, job: &Arc<HttpJob>) {
        let st = job.status.lock().clone();
        if matches!(st, Status::Paused | Status::Error(_)) {
            *job.status.lock() = Status::Probing;
            let mut segs = job.segs.lock();
            if !job.ranges.load(Acquire) {
                // can't resume without ranges: restart from zero
                for s in segs.iter() {
                    s.pos.store(0, Release);
                }
                segs.truncate(1);
            }
            drop(segs);
            self.clone().start(job.clone());
        }
    }

    pub fn remove(&self, id: u64) {
        let job = {
            let mut jobs = self.jobs.lock();
            let Some(i) = jobs.iter().position(|j| j.id == id) else {
                return;
            };
            jobs.remove(i)
        };
        job.cancel.lock().cancel();
        let done = *job.status.lock() == Status::Done;
        *job.status.lock() = Status::Paused;
        job.file.lock().take();
        if !done {
            let part = part_path(&job.path.lock());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let _ = std::fs::remove_file(part);
            });
        }
    }

    pub fn on_links_changed(self: &Arc<Self>) {
        for j in self.jobs.lock().clone() {
            self.ensure_workers(&j);
        }
    }

    pub fn save(&self) {
        let saved: Vec<Saved> = self
            .jobs
            .lock()
            .iter()
            .map(|j| Saved {
                id: j.id,
                url: j.url.clone(),
                name: j.name.lock().clone(),
                path: j.path.lock().clone(),
                total: j.total.load(Acquire),
                ranges: j.ranges.load(Acquire),
                probed: j.probed.load(Acquire),
                segs: j
                    .segs
                    .lock()
                    .iter()
                    .map(|s| (s.pos.load(Acquire), s.end.load(Acquire)))
                    .filter(|(p, e)| p < e)
                    .collect(),
                state: match &*j.status.lock() {
                    Status::Done => "done",
                    Status::Paused => "paused",
                    Status::Error(_) => "error",
                    _ => "active",
                }
                .into(),
                secs: j.secs(),
            })
            .collect();
        if let Ok(s) = serde_json::to_vec(&saved) {
            let tmp = self.save_file.with_extension("tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(tmp, &self.save_file);
            }
        }
    }

    fn load(self: &Arc<Self>) {
        let Ok(b) = std::fs::read(&self.save_file) else {
            return;
        };
        let Ok(saved) = serde_json::from_slice::<Vec<Saved>>(&b) else {
            return;
        };
        let mut max = 0;
        for s in saved {
            max = max.max(s.id);
            let j = HttpJob::new(s.id, s.url);
            *j.name.lock() = s.name;
            *j.path.lock() = s.path;
            j.total.store(s.total, Release);
            j.ranges.store(s.ranges, Release);
            j.probed.store(s.probed, Release);
            *j.segs.lock() = s
                .segs
                .into_iter()
                .map(|(p, e)| Seg::new(p, e, false))
                .collect();
            j.elapsed.lock().1 = s.secs;
            *j.status.lock() = match s.state.as_str() {
                "done" => Status::Done,
                "error" => Status::Error("interrupted".into()),
                _ => Status::Paused,
            };
            if s.state == "done" && !j.path.lock().exists() {
                continue; // file was moved or deleted; drop it from the list
            }
            self.jobs.lock().push(j.clone());
            if s.state == "active" {
                self.resume(&j);
            }
        }
        self.next_id.store(max + 1, Release);
    }
}

async fn fetch(
    job: &HttpJob,
    seg: &Seg,
    client: &reqwest::Client,
    counter: &AtomicU64,
    token: &CancellationToken,
) -> Result<()> {
    let ranged = job.ranges.load(Acquire);
    if !ranged {
        seg.pos.store(0, Release);
    }
    let start = seg.pos.load(Acquire);
    let end = seg.end.load(Acquire);
    if start >= end {
        return Ok(());
    }
    let mut req = client.get(&job.url);
    if ranged {
        req = req.header(RANGE, format!("bytes={}-{}", start, end - 1));
    }
    let resp = tokio::select! {
        r = req.send() => r?,
        _ = token.cancelled() => return Ok(()),
    };
    let st = resp.status();
    if ranged && st.as_u16() != 206 {
        bail!("server stopped allowing ranges ({st})");
    }
    if !st.is_success() {
        bail!("server said {st}");
    }
    let file = job.file.lock().clone().context("file closed")?;
    let mut body = resp.bytes_stream();
    loop {
        let next = tokio::select! {
            n = tokio::time::timeout(Duration::from_secs(30), body.next()) => n,
            _ = token.cancelled() => return Ok(()),
        };
        let chunk = match next {
            Err(_) => bail!("stalled"),
            Ok(None) => break,
            Ok(Some(Err(e))) => return Err(e.into()),
            Ok(Some(Ok(b))) => b,
        };
        let pos = seg.pos.load(Acquire);
        let end = seg.end.load(Acquire);
        if pos >= end {
            return Ok(());
        }
        let n = (chunk.len() as u64).min(end - pos) as usize;
        write_at(&file, &chunk[..n], pos)?;
        seg.pos.fetch_add(n as u64, AcqRel);
        counter.fetch_add(n as u64, Relaxed);
        if n < chunk.len() {
            return Ok(());
        }
    }
    if seg.end.load(Acquire) == UNKNOWN {
        let p = seg.pos.load(Acquire);
        seg.end.store(p, Release);
        job.total.store(p, Release);
        return Ok(());
    }
    if seg.rem() > 0 {
        bail!("server closed early");
    }
    Ok(())
}

#[cfg(windows)]
fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}
#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

async fn probe(client: &reqwest::Client, url: &str) -> Result<(Option<u64>, bool, String)> {
    let resp = client
        .get(url)
        .header(RANGE, "bytes=0-0")
        .send()
        .await
        .context("couldn't reach the server")?;
    let st = resp.status();
    if !st.is_success() {
        bail!("server said {st}");
    }
    let (total, ranges) = if st.as_u16() == 206 {
        let t = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit('/').next())
            .and_then(|v| v.trim().parse::<u64>().ok());
        (t, t.is_some())
    } else {
        (resp.content_length().filter(|n| *n > 0), false)
    };
    let mut name = resp
        .headers()
        .get(CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(disposition_name)
        .unwrap_or_else(|| guess_name(resp.url().as_str()));
    name = sanitize(&name);
    Ok((total, ranges, name))
}

fn disposition_name(v: &str) -> Option<String> {
    for part in v.split(';').map(str::trim) {
        if let Some(x) = part.strip_prefix("filename*=") {
            let x = x.splitn(3, '\'').nth(2).unwrap_or(x);
            return Some(
                percent_encoding::percent_decode_str(x.trim_matches('"'))
                    .decode_utf8_lossy()
                    .into_owned(),
            );
        }
    }
    for part in v.split(';').map(str::trim) {
        if let Some(x) = part.strip_prefix("filename=") {
            return Some(x.trim_matches('"').to_string());
        }
    }
    None
}

pub fn guess_name(u: &str) -> String {
    let parsed = url::Url::parse(u).ok();
    let seg = parsed
        .as_ref()
        .and_then(|p| p.path_segments())
        .and_then(|mut s| s.rfind(|x| !x.is_empty()))
        .map(|s| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8_lossy()
                .into_owned()
        });
    match seg {
        Some(s) => sanitize(&s),
        None => parsed
            .and_then(|p| p.host_str().map(String::from))
            .unwrap_or_else(|| "download".into()),
    }
}

fn sanitize(s: &str) -> String {
    let c: String = s
        .chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .trim_end_matches('.')
        .chars()
        .take(180)
        .collect();
    if c.is_empty() {
        "download".into()
    } else {
        c
    }
}

fn part_path(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".part");
    PathBuf::from(s)
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !part_path(&p).exists() {
        return p;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1.. {
        let p = dir.join(format!("{stem} ({n}){ext}"));
        if !p.exists() && !part_path(&p).exists() {
            return p;
        }
    }
    unreachable!()
}

fn short_err(e: &anyhow::Error) -> String {
    let s = format!("{e:#}");
    let s = s.replace("error sending request for url", "request failed");
    s.chars().take(90).collect()
}

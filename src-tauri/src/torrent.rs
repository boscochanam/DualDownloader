//! Magnets and .torrent files via librqbit (patched to rotate peer connections across links).
use anyhow::{Context, Result};
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState,
};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

pub struct TView {
    pub id: usize,
    pub name: String,
    pub total: u64,
    pub done: u64,
    pub speed: f64,
    pub status: &'static str,
    pub error: Option<String>,
    pub path: PathBuf,
    pub secs: f64,
}

pub struct Torrents {
    session: Arc<Session>,
    dir: PathBuf,
    // id -> (last progress, when, smoothed speed, active secs, finished secs)
    speed: Mutex<HashMap<usize, (u64, Instant, f64, f64)>>,
}

impl Torrents {
    pub async fn new(dir: PathBuf, data: &Path) -> Result<Arc<Self>> {
        let opts = SessionOptions {
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(data.join("torrents")),
            }),
            ..Default::default()
        };
        let session = Session::new_with_opts(dir.clone(), opts)
            .await
            .context("torrent engine failed to start")?;
        Ok(Arc::new(Torrents {
            session,
            dir,
            speed: Mutex::new(HashMap::new()),
        }))
    }

    pub fn set_links(&self, ips: Vec<Ipv4Addr>) {
        librqbit::dualdl_links::set_source_ips(ips);
    }

    pub async fn add(&self, add: AddTorrent<'static>) -> Result<usize> {
        let r = self
            .session
            .add_torrent(
                add,
                Some(AddTorrentOptions {
                    overwrite: true,
                    ..Default::default()
                }),
            )
            .await?;
        Ok(match r {
            AddTorrentResponse::Added(id, _) | AddTorrentResponse::AlreadyManaged(id, _) => id,
            AddTorrentResponse::ListOnly(_) => anyhow::bail!("list only"),
        })
    }

    pub async fn pause(&self, id: usize) -> Result<()> {
        let h = self.session.get(id.into()).context("gone")?;
        self.session.pause(&h).await
    }

    pub async fn resume(&self, id: usize) -> Result<()> {
        let h = self.session.get(id.into()).context("gone")?;
        self.session.unpause(&h).await
    }

    pub async fn remove(&self, id: usize) -> Result<()> {
        self.speed.lock().remove(&id);
        self.session.delete(id.into(), false).await
    }

    pub fn views(&self) -> Vec<TView> {
        let now = Instant::now();
        self.session.with_torrents(|it| {
            let mut sp = self.speed.lock();
            it.map(|(id, h)| {
                let s = h.stats();
                let e = sp.entry(id).or_insert((s.progress_bytes, now, 0.0, 0.0));
                let dt = now.duration_since(e.1).as_secs_f64();
                let live = matches!(s.state, TorrentStatsState::Live) && !s.finished;
                if dt >= 0.2 {
                    let inst = s.progress_bytes.saturating_sub(e.0) as f64 / dt;
                    e.2 = e.2 * 0.5 + inst * 0.5;
                    if live {
                        e.3 += dt;
                    }
                    e.0 = s.progress_bytes;
                    e.1 = now;
                }
                let status = if s.finished {
                    "done"
                } else {
                    match s.state {
                        TorrentStatsState::Initializing { .. } => "probing",
                        TorrentStatsState::Live => "active",
                        TorrentStatsState::Paused => "paused",
                        TorrentStatsState::Error => "error",
                    }
                };
                let name = h.name().unwrap_or_else(|| "Fetching magnet info…".into());
                TView {
                    id,
                    path: self.dir.join(&name),
                    name,
                    total: s.total_bytes,
                    done: s.progress_bytes,
                    speed: if status == "active" { e.2 } else { 0.0 },
                    status,
                    error: s.error.clone(),
                    secs: e.3,
                }
            })
            .collect()
        })
    }
}

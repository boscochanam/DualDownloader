//! Steam boost: a local LANCache-style forwarder.
//!
//! Steam looks up `lancache.steamcontent.com`; while boost is on that name points at this proxy.
//! Steam then sends plain-HTTP chunk requests with the real CDN host in the `Host` header. Each
//! request is forwarded on whichever link has the most spare capacity, so Steam's many parallel
//! chunk requests spread across every connection.
use crate::links::Links;
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::{combinators::BoxBody, BodyExt, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio_util::sync::CancellationToken;

pub const HEALTH_PATH: &str = "/__dualdl/health";
pub const STATS_PATH: &str = "/__dualdl/stats";
type Body = BoxBody<Bytes, std::io::Error>;

const HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Only Steam's own content servers are forwarded; anything else is refused, so this can never
/// act as a general proxy.
pub fn is_steam_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    if h == "lancache.steamcontent.com" {
        return false; // would loop back to us
    }
    h.ends_with(".steamcontent.com")
        || h.ends_with(".steampowered.com")
        || h.ends_with(".steamstatic.com")
        || (h.starts_with("steampipe") && h.ends_with(".akamaized.net"))
}

#[derive(Default)]
struct LinkState {
    inflight: AtomicUsize,
    bytes: AtomicU64,
    /// smoothed bytes/s seen on finished responses
    rate: Mutex<f64>,
}

#[derive(Serialize, Clone, Default)]
pub struct SteamStats {
    pub requests: u64,
    pub errors: u64,
    pub bytes: u64,
    pub active: usize,
    pub per_link: Vec<(String, u64)>,
    pub last_activity_ms: u64,
}

pub struct SteamProxy {
    links: Links,
    pub token: String,
    pub addr: SocketAddr,
    state: Mutex<HashMap<Option<Ipv4Addr>, Arc<LinkState>>>,
    clients: Mutex<HashMap<Option<Ipv4Addr>, reqwest::Client>>,
    upstream_override: Option<SocketAddr>,
    requests: AtomicU64,
    errors: AtomicU64,
    active: AtomicUsize,
    last_activity: AtomicU64,
    stop: CancellationToken,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Test hook: resolve every upstream name to one address.
struct FixedResolver(SocketAddr);
impl reqwest::dns::Resolve for FixedResolver {
    fn resolve(&self, _: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let a = self.0;
        Box::pin(async move { Ok(Box::new(std::iter::once(a)) as reqwest::dns::Addrs) })
    }
}

impl SteamProxy {
    /// Bind and start serving. Fails fast if the port is taken, before anything touches hosts.
    pub async fn start(
        links: Links,
        bind: SocketAddr,
        token: String,
        upstream_override: Option<SocketAddr>,
    ) -> anyhow::Result<Arc<Self>> {
        let listener = tokio::net::TcpListener::bind(bind).await.map_err(|e| {
            anyhow::anyhow!(
                "port {} is busy or blocked ({e}); Steam boost needs it free",
                bind.port()
            )
        })?;
        let addr = listener.local_addr()?;
        let me = Arc::new(SteamProxy {
            links,
            token,
            addr,
            state: Mutex::new(HashMap::new()),
            clients: Mutex::new(HashMap::new()),
            upstream_override,
            requests: AtomicU64::new(0),
            errors: AtomicU64::new(0),
            active: AtomicUsize::new(0),
            last_activity: AtomicU64::new(0),
            stop: CancellationToken::new(),
        });
        let srv = me.clone();
        tokio::spawn(async move {
            loop {
                let (sock, peer) = tokio::select! {
                    r = listener.accept() => match r { Ok(x) => x, Err(_) => continue },
                    _ = srv.stop.cancelled() => break,
                };
                if !peer.ip().is_loopback() {
                    continue; // never serve other machines
                }
                let _ = sock.set_nodelay(true);
                let (srv, stop) = (srv.clone(), srv.stop.clone());
                tokio::spawn(async move {
                    let svc = hyper::service::service_fn(move |req| {
                        let srv = srv.clone();
                        async move { Ok::<_, Infallible>(srv.handle(req).await) }
                    });
                    let conn = hyper::server::conn::http1::Builder::new()
                        .keep_alive(true)
                        .serve_connection(hyper_util::rt::TokioIo::new(sock), svc);
                    tokio::select! { _ = conn => {}, _ = stop.cancelled() => {} }
                });
            }
        });
        Ok(me)
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// True if Steam sent or received anything in the last `secs` seconds.
    pub fn active_within(&self, secs: u64) -> bool {
        self.active.load(Acquire) > 0
            || now_ms().saturating_sub(self.last_activity.load(Acquire)) < secs * 1000
    }

    pub fn stats(&self) -> SteamStats {
        let st = self.state.lock();
        let mut per_link: Vec<(String, u64)> = st
            .iter()
            .map(|(k, v)| {
                (
                    k.map(|i| i.to_string()).unwrap_or_else(|| "default".into()),
                    v.bytes.load(Relaxed),
                )
            })
            .collect();
        per_link.sort();
        SteamStats {
            requests: self.requests.load(Relaxed),
            errors: self.errors.load(Relaxed),
            bytes: per_link.iter().map(|x| x.1).sum(),
            active: self.active.load(Relaxed),
            per_link,
            last_activity_ms: self.last_activity.load(Relaxed),
        }
    }

    fn link_state(&self, ip: Option<Ipv4Addr>) -> Arc<LinkState> {
        self.state.lock().entry(ip).or_default().clone()
    }

    fn client(&self, ip: Option<Ipv4Addr>) -> reqwest::Client {
        self.clients
            .lock()
            .entry(ip)
            .or_insert_with(|| {
                let mut b = reqwest::Client::builder()
                    .http1_only()
                    .no_proxy()
                    .connect_timeout(Duration::from_secs(8))
                    .read_timeout(Duration::from_secs(30))
                    .pool_max_idle_per_host(32)
                    .tcp_nodelay(true);
                if let Some(ip) = ip {
                    b = b.local_address(IpAddr::V4(ip));
                }
                if let Some(a) = self.upstream_override {
                    b = b.dns_resolver(Arc::new(FixedResolver(a)));
                }
                b.build().expect("steam client")
            })
            .clone()
    }

    /// Choose the link with the most spare capacity: fewest in-flight requests per unit of speed.
    fn pick(&self, exclude: Option<Option<Ipv4Addr>>) -> Option<Ipv4Addr> {
        let ips = self.links.enabled_ips();
        let mut best: Option<(f64, Option<Ipv4Addr>)> = None;
        for ip in ips.iter().copied().map(Some) {
            if Some(ip) == exclude {
                continue;
            }
            let s = self.link_state(ip);
            let rate = s.rate.lock().max(1_000_000.0);
            let score = (s.inflight.load(Acquire) as f64 + 1.0) / rate;
            if best.map(|b| score < b.0).unwrap_or(true) {
                best = Some((score, ip));
            }
        }
        best.and_then(|b| b.1)
    }

    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Response<Body> {
        if req.uri().path() == HEALTH_PATH {
            return text(StatusCode::OK, self.token.clone());
        }
        if req.uri().path() == STATS_PATH {
            return text(
                StatusCode::OK,
                serde_json::to_string(&self.stats()).unwrap_or_default(),
            );
        }
        if req.method() != hyper::Method::GET && req.method() != hyper::Method::HEAD {
            return text(StatusCode::METHOD_NOT_ALLOWED, "only GET/HEAD".into());
        }
        let host = req
            .headers()
            .get(hyper::header::HOST)
            .and_then(|h| h.to_str().ok())
            .map(|h| h.split(':').next().unwrap_or("").to_string())
            .unwrap_or_default();
        if !is_steam_host(&host) {
            return text(
                StatusCode::FORBIDDEN,
                format!("not a Steam content host: {host}"),
            );
        }
        let pq = req
            .uri()
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/");
        let url = match self.upstream_override {
            Some(a) => format!("http://{host}:{}{pq}", a.port()),
            None => format!("http://{host}{pq}"),
        };
        self.requests.fetch_add(1, Relaxed);
        self.last_activity.store(now_ms(), Release);

        let first = self.pick(None);
        let tries = [Some(first), self.pick(Some(first)).map(Some)];
        let mut last_err = String::new();
        for ip in tries.into_iter().flatten() {
            let mut rb = self.client(ip).request(req.method().clone(), &url);
            for (k, v) in req.headers() {
                if !HOP.contains(&k.as_str()) {
                    rb = rb.header(k, v);
                }
            }
            let st = self.link_state(ip);
            st.inflight.fetch_add(1, AcqRel);
            match rb.send().await {
                Ok(up) => return self.relay(up, ip, st),
                Err(e) => {
                    st.inflight.fetch_sub(1, AcqRel);
                    last_err = e.to_string();
                }
            }
        }
        self.errors.fetch_add(1, Relaxed);
        text(
            StatusCode::BAD_GATEWAY,
            format!("upstream failed: {last_err}"),
        )
    }

    fn relay(
        self: &Arc<Self>,
        up: reqwest::Response,
        _ip: Option<Ipv4Addr>,
        st: Arc<LinkState>,
    ) -> Response<Body> {
        let mut resp = Response::builder().status(up.status().as_u16());
        for (k, v) in up.headers() {
            if !HOP.contains(&k.as_str()) {
                resp = resp.header(k, v);
            }
        }
        self.active.fetch_add(1, AcqRel);
        let guard = Finish {
            proxy: self.clone(),
            st: st.clone(),
            start: Instant::now(),
            bytes: 0,
        };
        let stream =
            futures::stream::unfold((up.bytes_stream(), guard), |(mut s, mut g)| async move {
                match s.next().await {
                    Some(Ok(b)) => {
                        g.bytes += b.len() as u64;
                        g.st.bytes.fetch_add(b.len() as u64, Relaxed);
                        g.proxy.last_activity.store(now_ms(), Release);
                        Some((Ok(Frame::data(b)), (s, g)))
                    }
                    Some(Err(e)) => {
                        g.proxy.errors.fetch_add(1, Relaxed);
                        Some((Err(std::io::Error::other(e)), (s, g)))
                    }
                    None => None,
                }
            });
        resp.body(BodyExt::boxed(StreamBody::new(stream)))
            .unwrap_or_else(|_| text(StatusCode::BAD_GATEWAY, "bad upstream headers".into()))
    }
}

/// Runs when a relayed body finishes or is dropped: frees the in-flight slot and updates speed.
struct Finish {
    proxy: Arc<SteamProxy>,
    st: Arc<LinkState>,
    start: Instant,
    bytes: u64,
}
impl Drop for Finish {
    fn drop(&mut self) {
        self.st.inflight.fetch_sub(1, AcqRel);
        self.proxy.active.fetch_sub(1, AcqRel);
        let secs = self.start.elapsed().as_secs_f64();
        if self.bytes > 256 * 1024 && secs > 0.01 {
            let sample = self.bytes as f64 / secs;
            let mut r = self.st.rate.lock();
            *r = if *r == 0.0 {
                sample
            } else {
                *r * 0.8 + sample * 0.2
            };
        }
    }
}

fn text(code: StatusCode, s: String) -> Response<Body> {
    Response::builder()
        .status(code)
        .header("content-type", "text/plain")
        .body(
            Full::new(Bytes::from(s))
                .map_err(|e: Infallible| match e {})
                .boxed(),
        )
        .unwrap()
}

/// Is a DualDownloader proxy with this token answering on `port`? Used by the guard.
pub async fn health(port: u16, token: &str) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let fut = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        s.write_all(
            format!("GET {HEALTH_PATH} HTTP/1.1\r\nHost: dualdl\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .ok()?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).await.ok()?;
        let t = String::from_utf8_lossy(&buf);
        Some(t.starts_with("HTTP/1.1 200") && t.ends_with(token))
    };
    matches!(
        tokio::time::timeout(Duration::from_millis(500), fut).await,
        Ok(Some(true))
    )
}

#[cfg(test)]
mod tests {
    use super::is_steam_host;
    #[test]
    fn host_allowlist() {
        for ok in [
            "cache2-sgp1.steamcontent.com",
            "google2.cdn.steampipe.steamcontent.com",
            "fastly.cdn.steampipe.steamcontent.com",
            "steampipe.akamaized.net",
            "CACHE1-SGP1.STEAMCONTENT.COM",
        ] {
            assert!(is_steam_host(ok), "{ok}");
        }
        for bad in [
            "lancache.steamcontent.com",
            "example.com",
            "steamcontent.com.evil.net",
            "evil-steamcontent.com",
            "akamaized.net",
            "",
            "127.0.0.1",
        ] {
            assert!(!is_steam_host(bad), "{bad}");
        }
    }
}

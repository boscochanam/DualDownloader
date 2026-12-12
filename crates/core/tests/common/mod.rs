//! A tiny, controllable HTTP/1.1 origin for tests: ranges, keep-alive, dropped connections,
//! and a record of which source IP fetched how many bytes.
#![allow(dead_code)]
use parking_lot::Mutex;
use rand::{rngs::StdRng, RngCore, SeedableRng};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone)]
pub struct Opts {
    pub size: usize,
    pub ranges: bool,
    pub send_len: bool,
    /// every Nth request sends half its body and then drops the connection
    pub drop_every: Option<usize>,
    /// "steam" mode: body depends on the path (chunk content), ~900 KB each
    pub per_path: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            size: 8 << 20,
            ranges: true,
            send_len: true,
            drop_every: None,
            per_path: false,
        }
    }
}

#[derive(Default)]
pub struct Seen {
    pub bytes_by_ip: HashMap<IpAddr, u64>,
    pub requests: Vec<(IpAddr, String, String, HashMap<String, String>)>,
}

pub struct Origin {
    pub addr: SocketAddr,
    pub data: Arc<Vec<u8>>,
    pub seen: Arc<Mutex<Seen>>,
}

pub fn blob(seed: u64, size: usize) -> Vec<u8> {
    let mut v = vec![0u8; size];
    StdRng::seed_from_u64(seed).fill_bytes(&mut v);
    v
}

pub fn chunk_for(path: &str) -> Vec<u8> {
    let h = Sha256::digest(path.as_bytes());
    blob(u64::from_le_bytes(h[..8].try_into().unwrap()), 900 * 1024)
}

pub fn sha(b: &[u8]) -> Vec<u8> {
    Sha256::digest(b).to_vec()
}

/// Source IPs usable for "two links" on this OS (Linux routes all of 127/8 to loopback).
pub fn two_links() -> Vec<Ipv4Addr> {
    let second = Ipv4Addr::new(127, 0, 0, 2);
    let ok = std::net::UdpSocket::bind((second, 0)).is_ok();
    if ok {
        vec![Ipv4Addr::LOCALHOST, second]
    } else {
        vec![Ipv4Addr::LOCALHOST]
    }
}

pub async fn start(o: Opts) -> Origin {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = SocketAddr::from(([127, 0, 0, 1], l.local_addr().unwrap().port()));
    let data = Arc::new(blob(42, o.size));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let count = Arc::new(AtomicUsize::new(0));
    let (d, s) = (data.clone(), seen.clone());
    tokio::spawn(async move {
        loop {
            let (mut sock, peer) = l.accept().await.unwrap();
            let (d, s, o, count) = (d.clone(), s.clone(), o.clone(), count.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                loop {
                    // read one request head
                    let head = loop {
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let h = String::from_utf8_lossy(&buf[..i]).to_string();
                            buf.drain(..i + 4);
                            break h;
                        }
                        let mut tmp = [0u8; 4096];
                        match sock.read(&mut tmp).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let mut lines = head.split("\r\n");
                    let path = lines
                        .next()
                        .unwrap_or("")
                        .split(' ')
                        .nth(1)
                        .unwrap_or("/")
                        .to_string();
                    let hdrs: HashMap<String, String> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                        .collect();
                    let body_all: Vec<u8> = if o.per_path {
                        chunk_for(&path)
                    } else {
                        (*d).clone()
                    };
                    let total = body_all.len();
                    s.lock().requests.push((
                        peer.ip(),
                        hdrs.get("host").cloned().unwrap_or_default(),
                        path.clone(),
                        hdrs.clone(),
                    ));
                    let range = hdrs
                        .get("range")
                        .and_then(|r| r.strip_prefix("bytes="))
                        .and_then(|r| {
                            let (a, b) = r.split_once('-')?;
                            let a: usize = a.parse().ok()?;
                            let b: usize = if b.is_empty() {
                                total - 1
                            } else {
                                b.parse().ok()?
                            };
                            Some((a, b.min(total - 1)))
                        });
                    let (status, start, end, extra) = match (range, o.ranges) {
                        (Some((a, b)), true) => (
                            "206 Partial Content",
                            a,
                            b + 1,
                            format!("Content-Range: bytes {a}-{b}/{total}\r\n"),
                        ),
                        _ => ("200 OK", 0, total, String::new()),
                    };
                    let len = if o.send_len || o.ranges {
                        format!("Content-Length: {}\r\n", end - start)
                    } else {
                        "Connection: close\r\n".into()
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\n{extra}{len}Accept-Ranges: {}\r\n\r\n",
                        if o.ranges { "bytes" } else { "none" }
                    );
                    if sock.write_all(resp.as_bytes()).await.is_err() {
                        return;
                    }
                    let n = count.fetch_add(1, Ordering::SeqCst) + 1;
                    let mut slice = &body_all[start..end];
                    let drop_now = o
                        .drop_every
                        .map(|k| n % k == 0 && slice.len() > 2)
                        .unwrap_or(false);
                    if drop_now {
                        slice = &slice[..slice.len() / 2];
                    }
                    for part in slice.chunks(64 * 1024) {
                        if sock.write_all(part).await.is_err() {
                            return;
                        }
                        *s.lock().bytes_by_ip.entry(peer.ip()).or_default() += part.len() as u64;
                    }
                    if drop_now || !(o.send_len || o.ranges) {
                        return;
                    }
                }
            });
        }
    });
    Origin { addr, data, seen }
}

//! Finds every adapter that can reach the internet and measures its live receive rate.
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SKIP: &[&str] = &[
    "tailscale",
    "vethernet",
    "loopback",
    "vmware",
    "virtualbox",
    "wsl",
    "hyper-v",
    "bluetooth",
    "zerotier",
    "wireguard",
    "teredo",
    "isatap",
];
const PHONE_HINTS: &[&str] = &[
    "ndis",
    "usb",
    "android",
    "iphone",
    "apple mobile",
    "rndis",
    "tether",
];

#[derive(Clone, Serialize)]
pub struct Link {
    pub ip: Ipv4Addr,
    pub label: String,
    pub name: String,
    pub phone: bool,
    pub enabled: bool,
    pub rate: f64,
    #[serde(skip)]
    pub index: u32,
}

#[derive(Default)]
struct Inner {
    manual: bool,
    links: Vec<Link>,
    disabled: HashSet<Ipv4Addr>,
    // index -> (rx_bytes, when)
    last_rx: HashMap<u32, (u64, Instant)>,
    // ips we already proved have internet (and when), or proved don't
    checked: HashMap<Ipv4Addr, (bool, Instant)>,
}

#[derive(Clone, Default)]
pub struct Links(Arc<Mutex<Inner>>);

impl Links {
    /// Fixed links (tests, or forcing specific source addresses). Never rescans.
    pub fn manual(ips: Vec<Ipv4Addr>) -> Self {
        let links = ips
            .into_iter()
            .enumerate()
            .map(|(i, ip)| Link {
                ip,
                label: format!("L{i}"),
                name: format!("manual {ip}"),
                phone: false,
                enabled: true,
                rate: 0.0,
                index: 0,
            })
            .collect();
        Links(Arc::new(Mutex::new(Inner {
            manual: true,
            links,
            ..Default::default()
        })))
    }

    pub fn snapshot(&self) -> Vec<Link> {
        self.0.lock().links.clone()
    }

    pub fn enabled_ips(&self) -> Vec<Ipv4Addr> {
        self.0
            .lock()
            .links
            .iter()
            .filter(|l| l.enabled)
            .map(|l| l.ip)
            .collect()
    }

    pub fn set_enabled(&self, ip: Ipv4Addr, on: bool) {
        let mut g = self.0.lock();
        if on {
            g.disabled.remove(&ip);
        } else {
            g.disabled.insert(ip);
        }
        let disabled = g.disabled.clone();
        for l in g.links.iter_mut() {
            l.enabled = !disabled.contains(&l.ip);
        }
    }

    /// Fast pass: refresh rates. Run often (every ~250 ms).
    pub fn sample_rates(&self) {
        if self.0.lock().manual {
            return;
        }
        let ifs = netdev::get_interfaces();
        let now = Instant::now();
        let mut g = self.0.lock();
        let inner = &mut *g;
        for l in inner.links.iter_mut() {
            let Some(rx) = ifs
                .iter()
                .find(|i| i.index == l.index)
                .and_then(|i| i.stats.as_ref())
                .map(|s| s.rx_bytes)
            else {
                continue;
            };
            if let Some((prev, t)) = inner.last_rx.get(&l.index) {
                let dt = now.duration_since(*t).as_secs_f64();
                if dt > 0.0 && rx >= *prev {
                    let inst = (rx - prev) as f64 / dt;
                    l.rate = l.rate * 0.4 + inst * 0.6;
                }
            }
            inner.last_rx.insert(l.index, (rx, now));
        }
    }

    /// Slow pass: discover links. Returns true when the set of enabled IPs changed.
    pub async fn rescan(&self) -> bool {
        if self.0.lock().manual {
            return false;
        }
        let before = self.enabled_ips();
        let mut cands = Vec::new();
        for i in netdev::get_interfaces() {
            let name = i.friendly_name.clone().unwrap_or_else(|| i.name.clone());
            let desc = i.description.clone().unwrap_or_default();
            let hay = format!("{} {}", name, desc).to_lowercase();
            if !i.is_up() || i.is_loopback() || SKIP.iter().any(|s| hay.contains(s)) {
                continue;
            }
            if i.gateway.is_none() {
                continue;
            }
            let Some(ip) = i
                .ipv4
                .iter()
                .map(|n| n.addr())
                .find(|a| !a.is_loopback() && !a.is_link_local() && !a.is_unspecified())
            else {
                continue;
            };
            let phone = PHONE_HINTS.iter().any(|h| hay.contains(h));
            cands.push((i.index, ip, name, desc, phone));
        }

        // Check reachability for IPs we haven't verified recently, all in parallel.
        let need: Vec<Ipv4Addr> = {
            let g = self.0.lock();
            cands
                .iter()
                .filter(|c| match g.checked.get(&c.1) {
                    Some((true, t)) => t.elapsed() > Duration::from_secs(60),
                    Some((false, t)) => t.elapsed() > Duration::from_secs(8),
                    None => true,
                })
                .map(|c| c.1)
                .collect()
        };
        let results = futures::future::join_all(need.iter().map(|ip| has_internet(*ip))).await;
        let mut g = self.0.lock();
        for (ip, ok) in need.into_iter().zip(results) {
            g.checked.insert(ip, (ok, Instant::now()));
        }
        let old: HashMap<Ipv4Addr, f64> = g.links.iter().map(|l| (l.ip, l.rate)).collect();
        let disabled = g.disabled.clone();
        let checked = g.checked.clone();
        let mut links: Vec<Link> = cands
            .into_iter()
            .filter(|c| checked.get(&c.1).map(|x| x.0).unwrap_or(false))
            .map(|(index, ip, name, desc, phone)| Link {
                ip,
                label: if phone {
                    "Phone".into()
                } else {
                    short_label(&name, &desc)
                },
                name,
                phone,
                enabled: !disabled.contains(&ip),
                rate: old.get(&ip).copied().unwrap_or(0.0),
                index,
            })
            .collect();
        links.sort_by_key(|l| (l.phone, l.index));
        g.links = links;
        drop(g);
        let after = self.enabled_ips();
        before != after
    }
}

fn short_label(name: &str, desc: &str) -> String {
    let h = format!("{name} {desc}").to_lowercase();
    if h.contains("wi-fi") || h.contains("wifi") || h.contains("wireless") || h.contains("wlan") {
        "Wi-Fi".into()
    } else if h.contains("ethernet") || h.contains("lan") {
        "LAN".into()
    } else {
        name.chars().take(14).collect()
    }
}

async fn has_internet(ip: Ipv4Addr) -> bool {
    let fut = async move {
        let s = tokio::net::TcpSocket::new_v4().ok()?;
        s.bind(SocketAddr::new(ip.into(), 0)).ok()?;
        s.connect(SocketAddr::from(([1, 1, 1, 1], 443))).await.ok()
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(3), fut).await,
        Ok(Some(_))
    )
}

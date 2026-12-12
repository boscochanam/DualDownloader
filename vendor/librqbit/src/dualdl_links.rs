//! DualDL patch: the set of local IPv4 addresses that outgoing peer connections rotate over.
use std::net::Ipv4Addr;
use std::sync::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};

static IPS: RwLock<Vec<Ipv4Addr>> = RwLock::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// Replace the rotation set. Empty (or a single link) means "let the OS choose".
pub fn set_source_ips(ips: Vec<Ipv4Addr>) {
    *IPS.write().unwrap_or_else(|e| e.into_inner()) = ips;
}

pub fn next_source_ip() -> Option<Ipv4Addr> {
    let ips = IPS.read().unwrap_or_else(|e| e.into_inner());
    if ips.len() < 2 {
        return None;
    }
    Some(ips[NEXT.fetch_add(1, Ordering::Relaxed) % ips.len()])
}

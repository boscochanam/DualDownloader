//! Live multi-link benchmark: `bench <url> <secs> <ip,ip|auto>...`
//! Runs the real HTTP engine once per link set and prints MB/s and each link's share.
use dualdl_core::{http::HttpEngine, links::Links};
use std::net::Ipv4Addr;
use std::sync::atomic::Ordering::Acquire;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (url, secs) = (a[0].clone(), a[1].parse::<u64>()?);
    for set in &a[2..] {
        let links = if set == "auto" {
            let l = Links::default();
            l.rescan().await;
            l
        } else {
            Links::manual(
                set.split(',')
                    .map(|s| s.parse::<Ipv4Addr>())
                    .collect::<Result<_, _>>()?,
            )
        };
        let ips = links.enabled_ips();
        let dir = tempfile::tempdir()?;
        let eng = HttpEngine::new(links, dir.path().join("dl"), dir.path());
        let id = eng.add(url.clone());
        tokio::time::sleep(Duration::from_secs(2)).await; // probe + ramp-up
        let job = eng.get(id).unwrap();
        let (b0, t0) = (job.done(), Instant::now());
        tokio::time::sleep(Duration::from_secs(secs)).await;
        let (b1, dt) = (job.done(), t0.elapsed().as_secs_f64());
        let per: Vec<String> = {
            let lb = job.link_bytes.lock();
            let tot: u64 = lb.values().map(|v| v.load(Acquire)).sum::<u64>().max(1);
            ips.iter()
                .map(|ip| {
                    let b = lb.get(ip).map(|v| v.load(Acquire)).unwrap_or(0);
                    format!("{ip} {:.0}%", 100.0 * b as f64 / tot as f64)
                })
                .collect()
        };
        println!(
            "{:<30} {:>6.1} MB/s   {}",
            set,
            (b1 - b0) as f64 / dt / 1048576.0,
            per.join("  ")
        );
        eng.remove(id);
        drop(eng);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

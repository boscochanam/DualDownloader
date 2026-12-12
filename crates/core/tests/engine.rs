mod common;
use common::*;
use dualdl_core::http::{HttpEngine, Status};
use dualdl_core::links::Links;
use std::time::{Duration, Instant};

async fn run(
    o: Opts,
    links: Vec<std::net::Ipv4Addr>,
) -> (Origin, std::path::PathBuf, tempfile::TempDir) {
    let origin = start(o).await;
    let dir = tempfile::tempdir().unwrap();
    let eng = HttpEngine::new(Links::manual(links), dir.path().join("dl"), dir.path());
    let id = eng.add(format!("http://{}/files/test.bin", origin.addr));
    let job = eng.get(id).unwrap();
    let t = Instant::now();
    loop {
        match job.status.lock().clone() {
            Status::Done => break,
            Status::Error(e) => panic!("download failed: {e}"),
            _ => {}
        }
        assert!(t.elapsed() < Duration::from_secs(60), "timed out");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let path = job.path.lock().clone();
    (origin, path, dir)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranged_download_is_exact_and_uses_every_link() {
    let links = two_links();
    let (origin, path, _d) = run(
        Opts {
            size: 24 << 20,
            ..Default::default()
        },
        links.clone(),
    )
    .await;
    assert_eq!(path.file_name().unwrap(), "test.bin");
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&origin.data));
    let seen = origin.seen.lock();
    for ip in links {
        let b = *seen
            .bytes_by_ip
            .get(&std::net::IpAddr::V4(ip))
            .unwrap_or(&0);
        assert!(b > (256 << 10), "link {ip} carried only {b} bytes");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survives_dropped_connections() {
    let (origin, path, _d) = run(
        Opts {
            size: 16 << 20,
            drop_every: Some(3),
            ..Default::default()
        },
        two_links(),
    )
    .await;
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&origin.data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_without_ranges() {
    let (origin, path, _d) = run(
        Opts {
            size: 3 << 20,
            ranges: false,
            ..Default::default()
        },
        two_links(),
    )
    .await;
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&origin.data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_without_length() {
    let (origin, path, _d) = run(
        Opts {
            size: 2 << 20,
            ranges: false,
            send_len: false,
            ..Default::default()
        },
        two_links(),
    )
    .await;
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&origin.data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume() {
    let origin = start(Opts {
        size: 64 << 20,
        ..Default::default()
    })
    .await;
    let dir = tempfile::tempdir().unwrap();
    let eng = HttpEngine::new(
        Links::manual(two_links()),
        dir.path().join("dl"),
        dir.path(),
    );
    let id = eng.add(format!("http://{}/big.bin", origin.addr));
    let job = eng.get(id).unwrap();
    while job.done() < (4 << 20) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    eng.pause(&job);
    let at = job.done();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(matches!(*job.status.lock(), Status::Paused));
    assert!(job.done() <= at + (2 << 20), "kept downloading after pause");
    eng.resume(&job);
    let t = Instant::now();
    while *job.status.lock() != Status::Done {
        assert!(t.elapsed() < Duration::from_secs(60));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        sha(&std::fs::read(&*job.path.lock()).unwrap()),
        sha(&origin.data)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dead_link_does_not_break_download() {
    // 192.0.2.1 (TEST-NET-1) is never a local address, so binding to it fails at once.
    let links = vec![
        std::net::Ipv4Addr::LOCALHOST,
        std::net::Ipv4Addr::new(192, 0, 2, 1),
    ];
    let (origin, path, _d) = run(
        Opts {
            size: 8 << 20,
            ..Default::default()
        },
        links,
    )
    .await;
    assert_eq!(sha(&std::fs::read(&path).unwrap()), sha(&origin.data));
}

mod common;
use common::*;
use dualdl_core::guard::{run, GuardOpts};
use dualdl_core::{hosts, links::Links, steam::SteamProxy};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const ORIGINAL: &str =
    "# test hosts\r\n109.94.209.70      fitgirlrepacks.in               # Fake FitGirl site\r\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn entry_lives_exactly_as_long_as_the_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let hp = dir.path().join("hosts");
    std::fs::write(&hp, ORIGINAL).unwrap();
    let origin = start(Opts::default()).await;
    let p = SteamProxy::start(
        Links::manual(two_links()),
        SocketAddr::from(([127, 0, 0, 1], 0)),
        "t0k".into(),
        Some(origin.addr),
    )
    .await
    .unwrap();
    let mut o = GuardOpts::new(p.addr.port(), "t0k".into());
    o.interval = Duration::from_millis(100);
    let hp2 = hp.clone();
    let g = tokio::spawn(async move { run(&hp2, o).await });

    let t = Instant::now();
    while !hosts::entry_present(&hp) {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "guard never added the entry"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        hosts::entry_present(&hp),
        "entry removed while proxy was healthy"
    );

    p.stop(); // simulates boost off / app exit / crash
    let t = Instant::now();
    g.await.unwrap().unwrap();
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "cleanup took {:?}",
        t.elapsed()
    );
    assert_eq!(
        std::fs::read(&hp).unwrap(),
        ORIGINAL.as_bytes(),
        "hosts not restored byte-for-byte"
    );
}

#[tokio::test]
async fn refuses_to_add_entry_without_a_live_proxy() {
    let dir = tempfile::tempdir().unwrap();
    let hp = dir.path().join("hosts");
    std::fs::write(&hp, ORIGINAL).unwrap();
    let r = run(&hp, GuardOpts::new(1, "x".into())).await;
    assert!(r.is_err());
    assert_eq!(std::fs::read(&hp).unwrap(), ORIGINAL.as_bytes());
}

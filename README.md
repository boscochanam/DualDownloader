# DualDownloader

Download over every connection at once. Plug your phone in with USB tethering and
DualDownloader splits each download across Ethernet, Wi-Fi and 5G, so they add up.

- **Opens in about 0.2 s.** A native window drawn on the CPU: no browser engine, no GPU start-up.
- **HTTP(S) links, magnets and .torrent files.** Paste a link anywhere, or drop a .torrent on the window.
- **Steam boost.** Steam downloads use every connection too (one admin prompt; the hosts entry exists
  only while DualDownloader is running).
- **Live view.** One ribbon per connection, merging into your total speed.

Windows 10/11, x64. Single `DualDownloader.exe`, no installer.

## Build

```
cargo build --release -p dualdownloader     # target/release/dualdownloader.exe
cargo test -p dualdl-core
```

`app/` is the window (Slint, `app/ui/app.slint`) and torrent glue; `crates/core` is the engine
(link discovery, multi-link HTTP, Steam proxy, hosts guard); `vendor/librqbit` is librqbit 9.1
patched to spread peer connections across links.

Data lives in `%LOCALAPPDATA%\DualDownloader` and downloads in `Downloads\DualDownloader`
(an existing `DualDL` folder from older builds is kept and used).

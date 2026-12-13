# DualDownloader

Download over every connection at once. Plug your phone in with USB tethering and
DualDownloader splits each download across Ethernet, Wi-Fi and 5G, so they add up.

<p align="center"><img src="app/icons/icon.png" width="96" alt="DualDownloader logo"></p>

[![DualDownloader demo: opens in 0.21 s, one-click Steam boost, then the same Steam download on Ethernet only (11.7 MB/s) and Ethernet + 5G (41 MB/s average) side by side](docs/media/demo.gif)](docs/media/demo.mp4)

*Real capture on Windows 11: the same Steam download runs at 11.7 MB/s on Ethernet alone and 41 MB/s on average
with the phone's 5G added. [Full 60 fps video](docs/media/demo.mp4).*

- **Opens in about 0.2 s.** A native window drawn on the CPU: no browser engine, no GPU start-up.
- **HTTP(S) links, magnets and .torrent files.** Paste a link anywhere, or drop a .torrent on the window.
- **Steam boost.** Steam downloads use every connection too (one admin prompt; the hosts entry exists
  only while DualDownloader is running).
- **Live view.** One ribbon per connection, merging into your total speed.

### Opens in 0.2 s

[![Click-to-window: DualDownloader 0.21 s vs the same app on WebView2, 0.69 s warm and 2.80 s cold](docs/media/launch.gif)](docs/media/launch.mp4)

*Measured on the same PC. The old WebView2 build of this app took 0.69 s warm and 2.8 s cold.*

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

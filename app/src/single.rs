//! One DualDownloader at a time. A second launch passes its arguments (links, magnets, .torrent paths)
//! to the running window and exits.
//!
//! Who is first is decided by a Windows named mutex, which is instant. Only when the mutex is
//! already taken do we connect to the running copy (loopback TCP, random port, secret token in
//! the data folder). We never probe a port blindly: on Windows a connect to a dead localhost
//! port can stall for ~2 s, which would wreck start-up time.
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Serialize, Deserialize)]
struct Door {
    port: u16,
    token: String,
}

#[derive(Serialize, Deserialize)]
struct Knock {
    token: String,
    args: Vec<String>,
}

pub enum Role {
    /// We are the running copy; keep the listener and serve knocks.
    First(Listener),
    /// Another copy got our arguments; exit now.
    Handed,
}

pub struct Listener {
    sock: TcpListener,
    token: String,
}

fn door_file(data: &Path) -> PathBuf {
    data.join("instance.json")
}

pub fn claim(data: &Path, args: &[String]) -> Role {
    if !first_by_mutex() {
        // Someone else runs. Their door file may lag a moment at their start-up, so retry briefly.
        for _ in 0..20 {
            if knock(data, args).is_ok() {
                return Role::Handed;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        // Could not reach it (e.g. it is exiting). Run anyway rather than do nothing.
    }
    let sock =
        TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).expect("bind loopback");
    let token = crate::boost::token();
    let door = Door {
        port: sock.local_addr().map(|a| a.port()).unwrap_or(0),
        token: token.clone(),
    };
    let _ = std::fs::write(
        door_file(data),
        serde_json::to_vec(&door).unwrap_or_default(),
    );
    Role::First(Listener { sock, token })
}

fn knock(data: &Path, args: &[String]) -> std::io::Result<()> {
    let door: Door = serde_json::from_slice(&std::fs::read(door_file(data))?)?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, door.port));
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(300))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    let mut line = serde_json::to_vec(&Knock {
        token: door.token,
        args: args.to_vec(),
    })?;
    line.push(b'\n');
    s.write_all(&line)?;
    let mut ok = String::new();
    BufReader::new(s).read_line(&mut ok)?;
    if ok.trim() == "ok" {
        Ok(())
    } else {
        Err(std::io::Error::other("refused"))
    }
}

impl Listener {
    /// Serve knocks on a background thread; `on_args` runs for each accepted one.
    pub fn serve(self, on_args: impl Fn(Vec<String>) + Send + 'static) {
        std::thread::spawn(move || {
            for s in self.sock.incoming().flatten() {
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                let mut r = BufReader::new(&s);
                let mut line = String::new();
                if r.read_line(&mut line).is_err() {
                    continue;
                }
                match serde_json::from_str::<Knock>(&line) {
                    Ok(k) if k.token == self.token => {
                        let _ = (&s).write_all(b"ok\n");
                        on_args(k.args);
                    }
                    _ => {
                        let _ = (&s).write_all(b"no\n");
                    }
                }
            }
        });
    }
}

#[cfg(windows)]
fn first_by_mutex() -> bool {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\DualDownloader-single-instance"
        .encode_utf16()
        .chain([0])
        .collect();
    // The handle is deliberately leaked: the mutex must live as long as the process.
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if h.is_null() {
        return true; // cannot tell; run rather than wait on a copy that may not exist
    }
    let err = unsafe { GetLastError() };
    err != ERROR_ALREADY_EXISTS
}

#[cfg(not(windows))]
fn first_by_mutex() -> bool {
    true
}

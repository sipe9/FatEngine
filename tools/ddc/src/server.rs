//! `fe-ddc serve`: a small HTTP server for the shared DDC tier on a trusted network. It stores
//! entries in the local tier's layout and accepts only well-formed entry paths
//! (`/<bucket>/<k0k1>/<64 hex>`) and uploads whose digest matches their payload, so clients
//! can neither escape the directory nor poison the cache with damaged data. An optional token
//! (`Authorization: Bearer`) gates every request.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use crate::{atomic_write, verified};

/// Largest accepted upload.
pub const MAX_ENTRY: usize = 1 << 31;

/// A running server.
#[derive(Debug)]
pub struct Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Stops accepting and waits for the accept loop.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the blocking accept.
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Serves `dir` on `bind` (e.g. `0.0.0.0:7878`; port 0 picks a free one).
pub fn serve(dir: &Path, bind: &str, token: Option<String>) -> std::io::Result<Server> {
    let listener = TcpListener::bind(bind)?;
    let addr = listener.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let dir = dir.to_path_buf();
    let token = Arc::new(token);
    let flag = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("fe-ddc-serve".into())
        .spawn(move || {
            for stream in listener.incoming() {
                if flag.load(Ordering::Acquire) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let (dir, token) = (dir.clone(), Arc::clone(&token));
                std::thread::spawn(move || {
                    let _ = handle(stream, &dir, token.as_deref());
                });
            }
        })?;
    Ok(Server {
        addr,
        stop,
        thread: Some(thread),
    })
}

/// `<bucket>/<k0k1>/<hex>` if the path names an entry, else `None`.
fn entry(path: &str) -> Option<PathBuf> {
    let mut parts = path.trim_start_matches('/').split('/');
    let (bucket, shard, name) = (parts.next()?, parts.next()?, parts.next()?);
    let lower_hex = |s: &str| {
        s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let ok = parts.next().is_none()
        && !bucket.is_empty()
        && bucket
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
        && name.len() == 64
        && lower_hex(name)
        && shard == &name[..2];
    ok.then(|| PathBuf::from(bucket).join(shard).join(name))
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}

fn handle(stream: TcpStream, dir: &Path, token: Option<&str>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
    let mut out = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut words = request_line.split_whitespace();
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let mut length = 0usize;
    let mut authorized = token.is_none();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if name.eq_ignore_ascii_case("content-length") {
                length = value.parse().unwrap_or(usize::MAX);
            } else if name.eq_ignore_ascii_case("authorization")
                && let Some(t) = token
            {
                authorized = value == format!("Bearer {t}");
            }
        }
    }
    if !authorized {
        return respond(&mut out, "401 Unauthorized", b"");
    }
    let Some(rel) = entry(path) else {
        return respond(&mut out, "400 Bad Request", b"not a DDC entry path");
    };
    let file = dir.join(rel);
    match method {
        "GET" | "HEAD" => match std::fs::read(&file) {
            Ok(data) if method == "GET" => respond(&mut out, "200 OK", &data),
            Ok(_) => respond(&mut out, "200 OK", b""),
            Err(_) => respond(&mut out, "404 Not Found", b""),
        },
        "PUT" => {
            if length > MAX_ENTRY {
                return respond(&mut out, "413 Payload Too Large", b"");
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body)?;
            if verified(&body).is_none() {
                return respond(
                    &mut out,
                    "400 Bad Request",
                    b"digest does not match payload",
                );
            }
            match atomic_write(&file, &body) {
                Ok(()) => respond(&mut out, "201 Created", b""),
                Err(_) => respond(&mut out, "500 Internal Server Error", b""),
            }
        }
        _ => respond(&mut out, "405 Method Not Allowed", b""),
    }
}

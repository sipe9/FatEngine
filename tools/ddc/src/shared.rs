//! The shared DDC tier (asset-pipeline.md: DDC; D-023): the same content-addressed entries as
//! the local tier, on a network share or an HTTP server, filled by CI and by anyone allowed to
//! write. A failing shared tier never fails a cook: it degrades to misses, and after a few
//! consecutive errors it is switched off for the rest of the process so dead servers cost no
//! repeated timeouts.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// Consecutive shared-tier failures before it is switched off for the process.
pub const MAX_FAILURES: u32 = 3;
/// Connect and read timeout of HTTP requests.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// Where the shared entries live. (`Debug` shows the token: log [`SharedTier::describe`].)
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SharedTier {
    /// A directory (network share, synced folder): the local tier's layout.
    Dir(PathBuf),
    /// An HTTP server (`fe-ddc serve`): `GET`/`PUT <base>/<bucket>/<k0k1>/<key hex>`.
    Http {
        host: String,
        port: u16,
        prefix: String,
        token: Option<String>,
    },
}

impl SharedTier {
    /// Where it is, for logs (never the token).
    pub fn describe(&self) -> String {
        match self {
            SharedTier::Dir(path) => path.display().to_string(),
            SharedTier::Http {
                host, port, prefix, ..
            } => format!("http://{host}:{port}/{prefix}"),
        }
    }

    /// Parses `FE_DDC_SHARED`: `http://host[:port][/prefix]` or a directory path.
    pub fn parse(spec: &str, token: Option<String>) -> Result<SharedTier, String> {
        if let Some(rest) = spec.strip_prefix("http://") {
            let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
            let (host, port) = match authority.rsplit_once(':') {
                Some((h, p)) => (
                    h,
                    p.parse::<u16>()
                        .map_err(|_| format!("bad port in {spec}"))?,
                ),
                None => (authority, 80),
            };
            if host.is_empty() {
                return Err(format!("no host in {spec}"));
            }
            Ok(SharedTier::Http {
                host: host.to_owned(),
                port,
                prefix: prefix.trim_matches('/').to_owned(),
                token,
            })
        } else if spec.starts_with("https://") {
            Err("https is not supported by the built-in client; use a directory or http on a trusted network".into())
        } else {
            Ok(SharedTier::Dir(PathBuf::from(spec)))
        }
    }
}

/// The shared tier with its health.
#[derive(Debug)]
pub(crate) struct Shared {
    pub tier: SharedTier,
    pub writable: bool,
    failures: AtomicU32,
    offline: AtomicBool,
}

/// The relative location of an entry: `<bucket>/<k0k1>/<hex>`.
pub(crate) fn entry_path(bucket: &str, hex: &str) -> String {
    format!("{bucket}/{}/{hex}", &hex[..2])
}

impl Shared {
    pub fn new(tier: SharedTier, writable: bool) -> Shared {
        Shared {
            tier,
            writable,
            failures: AtomicU32::new(0),
            offline: AtomicBool::new(false),
        }
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::Relaxed)
    }

    fn record<T>(&self, result: Result<T, String>) -> Result<T, String> {
        match &result {
            Ok(_) => self.failures.store(0, Ordering::Relaxed),
            Err(_) => {
                if self.failures.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_FAILURES {
                    self.offline.store(true, Ordering::Relaxed);
                }
            }
        }
        result
    }

    /// The raw entry (digest + payload) or `None` if absent.
    pub fn get(&self, rel: &str) -> Result<Option<Vec<u8>>, String> {
        if self.is_offline() {
            return Err("shared DDC offline".into());
        }
        let result = match &self.tier {
            SharedTier::Dir(root) => match std::fs::read(root.join(rel)) {
                Ok(data) => Ok(Some(data)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.to_string()),
            },
            SharedTier::Http { .. } => {
                self.http("GET", rel, None)
                    .map(|(status, body)| match status {
                        200 => Some(body),
                        _ => None,
                    })
            }
        };
        self.record(result)
    }

    /// Stores a raw entry (digest + payload).
    pub fn put(&self, rel: &str, data: &[u8]) -> Result<(), String> {
        if !self.writable {
            return Ok(());
        }
        if self.is_offline() {
            return Err("shared DDC offline".into());
        }
        let result = match &self.tier {
            SharedTier::Dir(root) => {
                crate::atomic_write(&root.join(rel), data).map_err(|e| e.to_string())
            }
            SharedTier::Http { .. } => self.http("PUT", rel, Some(data)).and_then(|(status, _)| {
                if (200..300).contains(&status) {
                    Ok(())
                } else {
                    Err(format!("PUT returned {status}"))
                }
            }),
        };
        self.record(result)
    }

    /// One HTTP/1.1 request with `Connection: close`: (status, body).
    fn http(&self, method: &str, rel: &str, body: Option<&[u8]>) -> Result<(u16, Vec<u8>), String> {
        let SharedTier::Http {
            host,
            port,
            prefix,
            token,
        } = &self.tier
        else {
            return Err("not an HTTP tier".into());
        };
        let addr = (host.as_str(), *port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?
            .next()
            .ok_or("host did not resolve")?;
        let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).map_err(|e| e.to_string())?;
        stream
            .set_read_timeout(Some(TIMEOUT))
            .map_err(|e| e.to_string())?;
        stream
            .set_write_timeout(Some(TIMEOUT))
            .map_err(|e| e.to_string())?;
        let path = if prefix.is_empty() {
            format!("/{rel}")
        } else {
            format!("/{prefix}/{rel}")
        };
        let mut head =
            format!("{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n");
        if let Some(t) = token {
            head.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        head.push_str(&format!(
            "Content-Length: {}\r\n\r\n",
            body.map_or(0, <[u8]>::len)
        ));
        stream
            .write_all(head.as_bytes())
            .map_err(|e| e.to_string())?;
        if let Some(b) = body {
            stream.write_all(b).map_err(|e| e.to_string())?;
        }
        stream.flush().map_err(|e| e.to_string())?;
        let mut reader = BufReader::new(stream);
        let mut status_line = String::new();
        reader
            .read_line(&mut status_line)
            .map_err(|e| e.to_string())?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| format!("bad HTTP status line {status_line:?}"))?;
        let mut length: Option<usize> = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).map_err(|e| e.to_string())?;
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().ok();
            }
        }
        let mut body = Vec::new();
        match length {
            Some(n) => {
                body.resize(n, 0);
                reader.read_exact(&mut body).map_err(|e| e.to_string())?;
            }
            None => {
                reader.read_to_end(&mut body).map_err(|e| e.to_string())?;
            }
        }
        if status >= 500 || status == 401 || status == 403 {
            return Err(format!("{method} {path}: HTTP {status}"));
        }
        Ok((status, body))
    }
}

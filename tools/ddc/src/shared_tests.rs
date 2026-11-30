//! The shared tier: directory and HTTP, write-back, integrity, failures.

use std::io::{Read, Write};
use std::net::TcpStream;

use crate::server::serve;
use crate::{Ddc, Key, SharedTier, hex};

fn key(n: u8) -> Key {
    [n; 32]
}

#[test]
fn a_shared_directory_serves_other_machines_and_fills_their_local_tier() {
    let dir = tempfile::tempdir().unwrap();
    let shared = SharedTier::Dir(dir.path().join("shared"));
    let ci = Ddc::with_shared(dir.path().join("ci"), shared.clone(), true);
    ci.put("textures", &key(1), b"bc7 data").unwrap();
    // A developer machine: empty local tier, read-only shared tier.
    let dev = Ddc::with_shared(dir.path().join("dev"), shared, false);
    assert_eq!(
        dev.get("textures", &key(1)).as_deref(),
        Some(&b"bc7 data"[..])
    );
    assert_eq!(
        dev.get("textures", &key(1)).as_deref(),
        Some(&b"bc7 data"[..])
    );
    let stats = dev.stats();
    assert_eq!(
        (stats.hits, stats.shared_hits, stats.misses),
        (2, 1, 0),
        "second read is local"
    );
    // Read-only: the developer's own entries stay local.
    dev.put("textures", &key(2), b"local only").unwrap();
    let other = Ddc::with_shared(
        dir.path().join("other"),
        SharedTier::Dir(dir.path().join("shared")),
        false,
    );
    assert_eq!(other.get("textures", &key(2)), None);
}

#[test]
fn http_tier_round_trips_with_a_token_and_rejects_bad_data() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(
        &dir.path().join("server"),
        "127.0.0.1:0",
        Some("secret".into()),
    )
    .unwrap();
    let url = format!("http://{}/", server.addr());
    let tier = |token: &str| SharedTier::parse(&url, Some(token.to_owned())).unwrap();
    let ci = Ddc::with_shared(dir.path().join("ci"), tier("secret"), true);
    ci.put("shaders", &key(3), b"dxil").unwrap();
    assert_eq!(ci.stats().shared_errors, 0);
    let dev = Ddc::with_shared(dir.path().join("dev"), tier("secret"), false);
    assert_eq!(dev.get("shaders", &key(3)).as_deref(), Some(&b"dxil"[..]));
    assert_eq!(dev.stats().shared_hits, 1);
    // Absent entries are plain misses, not errors.
    assert_eq!(dev.get("shaders", &key(4)), None);
    assert_eq!(dev.stats().shared_errors, 0);
    // A corrupt entry on the server is a miss and is not copied locally.
    let entry = dir
        .path()
        .join("server")
        .join("shaders")
        .join(&hex(&key(5))[..2])
        .join(hex(&key(5)));
    std::fs::create_dir_all(entry.parent().unwrap()).unwrap();
    std::fs::write(&entry, [0u8; 40]).unwrap();
    assert_eq!(dev.get("shaders", &key(5)), None);
    assert!(
        !dir.path()
            .join("dev")
            .join("shaders")
            .join(&hex(&key(5))[..2])
            .join(hex(&key(5)))
            .exists()
    );
    // The wrong token: errors, never a hit.
    let intruder = Ddc::with_shared(dir.path().join("x"), tier("guess"), true);
    assert_eq!(intruder.get("shaders", &key(3)), None);
    assert!(intruder.stats().shared_errors > 0);
}

fn raw(addr: std::net::SocketAddr, request: &[u8]) -> String {
    let mut s = TcpStream::connect(addr).unwrap();
    s.write_all(request).unwrap();
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out
}

#[test]
fn the_server_accepts_only_entry_paths_and_intact_uploads() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(dir.path(), "127.0.0.1:0", None).unwrap();
    let addr = server.addr();
    let name = hex(&key(6));
    for path in [
        "/../../etc/passwd",
        "/shaders/zz/abc",
        "/Shaders/aa/aa",
        &format!("/s/ff/{name}"),
    ] {
        let reply = raw(
            addr,
            format!("GET {path} HTTP/1.1\r\nContent-Length: 0\r\n\r\n").as_bytes(),
        );
        assert!(reply.starts_with("HTTP/1.1 400"), "{path}: {reply}");
    }
    let bad = b"0123456789012345678901234567890123456789";
    let reply = raw(
        addr,
        &[
            format!(
                "PUT /s/{}/{name} HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                &name[..2],
                bad.len()
            )
            .as_bytes(),
            bad,
        ]
        .concat(),
    );
    assert!(
        reply.starts_with("HTTP/1.1 400"),
        "damaged upload accepted: {reply}"
    );
    assert!(!dir.path().join("s").exists());
}

#[test]
fn a_dead_server_degrades_to_misses_and_is_switched_off() {
    let dir = tempfile::tempdir().unwrap();
    let server = serve(dir.path(), "127.0.0.1:0", None).unwrap();
    let url = format!("http://{}", server.addr());
    server.stop();
    let ddc = Ddc::with_shared(
        dir.path().join("local"),
        SharedTier::parse(&url, None).unwrap(),
        true,
    );
    ddc.put("s", &key(7), b"local still works").unwrap();
    assert_eq!(
        ddc.get("s", &key(7)).as_deref(),
        Some(&b"local still works"[..])
    );
    let start = std::time::Instant::now();
    for n in 10..40 {
        assert_eq!(ddc.get("s", &key(n)), None);
    }
    // Three failures switch the tier off: the rest cost nothing.
    assert!(start.elapsed() < std::time::Duration::from_secs(10));
    assert!(ddc.stats().shared_errors >= 3);
    assert!(SharedTier::parse("https://example.com", None).is_err());
}

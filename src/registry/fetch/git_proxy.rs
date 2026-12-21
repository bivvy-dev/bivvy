//! Loopback TCP proxy that forwards a git connection only to checked addresses.
//!
//! Used for `git://` sources (preserving the original `host=` header in the
//! initial pkt-line) and for `https://` sources on git versions older than
//! 2.37 (tunneling TLS through HTTP `CONNECT` while preserving SNI and
//! certificate hostname verification).

use anyhow::{bail, Result};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECT_HEAD_BYTES: usize = 8192;

#[derive(Default)]
struct ActiveStreams {
    next_id: AtomicU64,
    streams: Mutex<Vec<(u64, TcpStream)>>,
}

impl ActiveStreams {
    fn register(&self, stream: &TcpStream) -> Option<u64> {
        let cloned = stream.try_clone().ok()?;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id, cloned));
        Some(id)
    }

    fn unregister(&self, registration: Option<u64>) {
        let Some(target_id) = registration else {
            return;
        };
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.retain(|(id, _)| *id != target_id);
    }

    fn shutdown_all(&self) {
        let streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        for (_, stream) in streams.iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

/// How the local loopback proxy speaks to git before relaying raw bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProxyMode {
    /// Native `git://` transport: rewrite `host=` in the first pkt-line.
    GitProtocol {
        /// The original host (and non-default port) to put in `host=`.
        host_header: String,
    },
    /// HTTP `CONNECT` tunnel for `https://` on git older than 2.37.
    HttpConnect {
        /// The `host:port` authority the `CONNECT` line must match.
        expected_authority: String,
    },
}

/// An ephemeral loopback TCP proxy that connects upstream only to checked addresses.
pub(crate) struct PinnedGitProxy {
    listen_addr: SocketAddr,
    shutdown: Arc<AtomicBool>,
    active_streams: Arc<ActiveStreams>,
    accept_thread: Option<JoinHandle<()>>,
}

impl PinnedGitProxy {
    /// Bind on `127.0.0.1:0` and forward connections only to `targets`, tried in order.
    pub(crate) fn start(targets: Vec<SocketAddr>, mode: ProxyMode) -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let listen_addr = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let active_streams = Arc::new(ActiveStreams::default());
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_streams = Arc::clone(&active_streams);

        let accept_thread = thread::spawn(move || {
            accept_loop(listener, targets, mode, thread_shutdown, thread_streams);
        });

        Ok(Self {
            listen_addr,
            shutdown,
            active_streams,
            accept_thread: Some(accept_thread),
        })
    }

    /// The ephemeral loopback port the proxy is listening on.
    pub(crate) fn port(&self) -> u16 {
        self.listen_addr.port()
    }
}

impl Drop for PinnedGitProxy {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.active_streams.shutdown_all();
        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_secs(1));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

fn accept_loop(
    listener: TcpListener,
    targets: Vec<SocketAddr>,
    mode: ProxyMode,
    shutdown: Arc<AtomicBool>,
    active_streams: Arc<ActiveStreams>,
) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = incoming else {
            continue;
        };
        let targets = targets.clone();
        let mode = mode.clone();
        let worker_streams = Arc::clone(&active_streams);
        let worker_shutdown = Arc::clone(&shutdown);
        workers.push(thread::spawn(move || {
            handle_connection(stream, &targets, &mode, &worker_streams, &worker_shutdown);
        }));
    }
    active_streams.shutdown_all();
    for worker in workers {
        let _ = worker.join();
    }
}

fn handle_connection(
    client: TcpStream,
    targets: &[SocketAddr],
    mode: &ProxyMode,
    active_streams: &ActiveStreams,
    shutdown: &AtomicBool,
) {
    let client_reg = active_streams.register(&client);
    if shutdown.load(Ordering::SeqCst) {
        let _ = client.shutdown(Shutdown::Both);
        active_streams.unregister(client_reg);
        return;
    }
    let outcome = match mode {
        ProxyMode::GitProtocol { host_header } => {
            handle_git_protocol(client, targets, host_header, active_streams, shutdown)
        }
        ProxyMode::HttpConnect { expected_authority } => handle_http_connect(
            client,
            targets,
            expected_authority,
            active_streams,
            shutdown,
        ),
    };
    active_streams.unregister(client_reg);
    if let Err(error) = outcome {
        tracing::debug!("Pinned git proxy connection ended: {error}");
    }
}

fn handle_git_protocol(
    mut client: TcpStream,
    targets: &[SocketAddr],
    host_header: &str,
    active_streams: &ActiveStreams,
    shutdown: &AtomicBool,
) -> Result<()> {
    client.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let Some(first_packet) = read_and_rewrite_git_pkt_line(&mut client, host_header)? else {
        return Ok(());
    };
    client.set_read_timeout(None)?;

    let mut upstream = connect_to_targets(targets)?;
    let upstream_reg = active_streams.register(&upstream);
    if shutdown.load(Ordering::SeqCst) {
        let _ = upstream.shutdown(Shutdown::Both);
        active_streams.unregister(upstream_reg);
        return Ok(());
    }
    let result = (|| -> Result<()> {
        upstream.write_all(&first_packet)?;
        upstream.flush()?;
        relay_streams(client, upstream);
        Ok(())
    })();
    active_streams.unregister(upstream_reg);
    result
}

fn handle_http_connect(
    mut client: TcpStream,
    targets: &[SocketAddr],
    expected_authority: &str,
    active_streams: &ActiveStreams,
    shutdown: &AtomicBool,
) -> Result<()> {
    client.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
    let Some((head, leftover)) = read_http_request_head(&mut client)? else {
        return Ok(());
    };
    client.set_read_timeout(None)?;

    let authorized = parse_connect_authority(&head)
        .is_some_and(|authority| authority_matches(&authority, expected_authority));
    if !authorized {
        let _ = client.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        let _ = client.flush();
        return Ok(());
    }

    let mut upstream = match connect_to_targets(targets) {
        Ok(stream) => stream,
        Err(error) => {
            let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
            let _ = client.flush();
            return Err(error.into());
        }
    };
    let upstream_reg = active_streams.register(&upstream);
    if shutdown.load(Ordering::SeqCst) {
        let _ = upstream.shutdown(Shutdown::Both);
        active_streams.unregister(upstream_reg);
        return Ok(());
    }

    let result = (|| -> Result<()> {
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
        client.flush()?;

        if !leftover.is_empty() {
            upstream.write_all(&leftover)?;
            upstream.flush()?;
        }

        relay_streams(client, upstream);
        Ok(())
    })();
    active_streams.unregister(upstream_reg);
    result
}

fn connect_to_targets(targets: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last_error = None;
    for target in targets {
        match TcpStream::connect_timeout(target, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "no checked target addresses")
    }))
}

fn relay_streams(mut client: TcpStream, mut upstream: TcpStream) {
    let Ok(mut client_reader) = client.try_clone() else {
        return;
    };
    let Ok(mut upstream_writer) = upstream.try_clone() else {
        return;
    };

    let client_to_upstream = thread::spawn(move || {
        let _ = io::copy(&mut client_reader, &mut upstream_writer);
        let _ = upstream_writer.shutdown(Shutdown::Write);
    });

    let _ = io::copy(&mut upstream, &mut client);
    let _ = client.shutdown(Shutdown::Write);
    let _ = client_to_upstream.join();
}

fn read_and_rewrite_git_pkt_line(
    reader: &mut impl Read,
    host_header: &str,
) -> Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    if !read_exact_or_eof(reader, &mut len_buf)? {
        return Ok(None);
    }

    let Some(total_len) = parse_pkt_line_length(&len_buf) else {
        return Ok(Some(len_buf.to_vec()));
    };
    if total_len < 4 {
        return Ok(Some(len_buf.to_vec()));
    }

    let mut payload = vec![0u8; total_len - 4];
    reader.read_exact(&mut payload)?;
    Ok(Some(rewrite_git_pkt_line(&payload, host_header)?))
}

fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut read_so_far = 0;
    while read_so_far < buf.len() {
        let count = reader.read(&mut buf[read_so_far..])?;
        if count == 0 {
            if read_so_far == 0 {
                return Ok(false);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed mid-header",
            ));
        }
        read_so_far += count;
    }
    Ok(true)
}

fn parse_pkt_line_length(len_buf: &[u8; 4]) -> Option<usize> {
    let hex_text = std::str::from_utf8(len_buf).ok()?;
    usize::from_str_radix(hex_text, 16).ok()
}

fn rewrite_git_pkt_line(payload: &[u8], host_header: &str) -> Result<Vec<u8>> {
    let mut rewritten = Vec::with_capacity(payload.len() + host_header.len() + 8);
    let mut replaced = false;
    for (index, segment) in payload.split(|&byte| byte == 0).enumerate() {
        if index > 0 {
            rewritten.push(0);
        }
        if !replaced && segment.starts_with(b"host=") {
            rewritten.extend_from_slice(b"host=");
            rewritten.extend_from_slice(host_header.as_bytes());
            replaced = true;
        } else {
            rewritten.extend_from_slice(segment);
        }
    }

    let total_len = rewritten.len() + 4;
    if total_len > 0xffff {
        bail!("Rewritten git pkt-line exceeds maximum pkt-line length");
    }

    let mut framed = Vec::with_capacity(total_len);
    framed.extend_from_slice(format!("{total_len:04x}").as_bytes());
    framed.extend_from_slice(&rewritten);
    Ok(framed)
}

fn read_http_request_head(reader: &mut impl Read) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            if buffer.is_empty() {
                return Ok(None);
            }
            bail!("HTTP CONNECT request ended before header terminator");
        }
        buffer.extend_from_slice(&chunk[..count]);
        if let Some(pos) = find_header_end(&buffer) {
            let leftover = buffer.split_off(pos);
            return Ok(Some((buffer, leftover)));
        }
        if buffer.len() > MAX_CONNECT_HEAD_BYTES {
            bail!("HTTP CONNECT request headers exceeded {MAX_CONNECT_HEAD_BYTES} bytes");
        }
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn parse_connect_authority(head: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(head).ok()?;
    let request_line = text.split("\r\n").next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?;
    let authority = parts.next()?;
    let version = parts.next()?;
    if parts.next().is_some() || method != "CONNECT" || !version.starts_with("HTTP/1.") {
        return None;
    }
    Some(authority.to_string())
}

fn authority_matches(requested: &str, expected: &str) -> bool {
    let Some((req_host, req_port)) = requested.rsplit_once(':') else {
        return false;
    };
    let Some((exp_host, exp_port)) = expected.rsplit_once(':') else {
        return false;
    };
    req_host.eq_ignore_ascii_case(exp_host) && req_port == exp_port
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::IpAddr;

    fn start_echo_server() -> (SocketAddr, JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut received = Vec::new();
            let _ = stream.read_to_end(&mut received);
            let _ = stream.write_all(b"pong");
            let _ = stream.shutdown(Shutdown::Write);
            received
        });
        (addr, handle)
    }

    #[test]
    fn rewrites_git_protocol_v2_host_header_and_updates_pkt_line_length() {
        let payload = b"git-upload-pack /org/repo.git\0host=127.0.0.1:54321\0\0version=2\0";
        let framed = rewrite_git_pkt_line(payload, "templates.example").unwrap();
        let expected_payload =
            b"git-upload-pack /org/repo.git\0host=templates.example\0\0version=2\0";
        let expected_len = format!("{:04x}", expected_payload.len() + 4);

        assert_eq!(&framed[..4], expected_len.as_bytes());
        assert_eq!(&framed[4..], expected_payload);
    }

    #[test]
    fn rewrites_git_protocol_v0_host_header_with_custom_port() {
        let payload = b"git-upload-pack /org/repo.git\0host=127.0.0.1:54321\0";
        let framed = rewrite_git_pkt_line(payload, "templates.example:19418").unwrap();
        let expected_payload = b"git-upload-pack /org/repo.git\0host=templates.example:19418\0";
        let expected_len = format!("{:04x}", expected_payload.len() + 4);

        assert_eq!(&framed[..4], expected_len.as_bytes());
        assert_eq!(&framed[4..], expected_payload);
    }

    #[test]
    fn preserves_git_pkt_line_without_host_header() {
        let payload = b"git-upload-pack /org/repo.git\0";
        let framed = rewrite_git_pkt_line(payload, "templates.example").unwrap();
        let expected_len = format!("{:04x}", payload.len() + 4);

        assert_eq!(&framed[..4], expected_len.as_bytes());
        assert_eq!(&framed[4..], payload);
    }

    #[test]
    fn git_protocol_proxy_rewrites_host_and_falls_back_across_checked_targets() {
        let (server_addr, server_handle) = start_echo_server();
        let unreachable_target =
            SocketAddr::new(IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]), server_addr.port());
        let proxy = PinnedGitProxy::start(
            vec![unreachable_target, server_addr],
            ProxyMode::GitProtocol {
                host_header: "templates.example:19418".to_string(),
            },
        )
        .unwrap();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
        let payload = format!(
            "git-upload-pack /org/repo.git\0host=127.0.0.1:{}\0\0version=2\0",
            proxy.port()
        );
        let packet = format!("{:04x}{payload}", payload.len() + 4);
        client.write_all(packet.as_bytes()).unwrap();
        client.shutdown(Shutdown::Write).unwrap();

        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        drop(proxy);

        let received = server_handle.join().unwrap();
        let expected_payload =
            b"git-upload-pack /org/repo.git\0host=templates.example:19418\0\0version=2\0";
        let expected = [
            format!("{:04x}", expected_payload.len() + 4).as_bytes(),
            expected_payload,
        ]
        .concat();
        assert_eq!(received, expected);
        assert_eq!(reply, b"pong");
    }

    #[test]
    fn http_connect_proxy_tunnels_matching_authority_to_checked_target() {
        let (server_addr, server_handle) = start_echo_server();
        let unreachable_target =
            SocketAddr::new(IpAddr::from([0, 0, 0, 0, 0, 0, 0, 1]), server_addr.port());
        let proxy = PinnedGitProxy::start(
            vec![unreachable_target, server_addr],
            ProxyMode::HttpConnect {
                expected_authority: "templates.example:443".to_string(),
            },
        )
        .unwrap();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
        client
            .write_all(
                b"CONNECT TEMPLATES.EXAMPLE:443 HTTP/1.1\r\nHost: TEMPLATES.EXAMPLE:443\r\n\r\n",
            )
            .unwrap();

        let mut response_buf = [0u8; 64];
        let count = client.read(&mut response_buf).unwrap();
        assert_eq!(
            &response_buf[..count],
            b"HTTP/1.1 200 Connection Established\r\n\r\n"
        );

        client.write_all(b"tls-hello").unwrap();
        client.shutdown(Shutdown::Write).unwrap();

        let mut reply = Vec::new();
        client.read_to_end(&mut reply).unwrap();
        drop(proxy);

        assert_eq!(server_handle.join().unwrap(), b"tls-hello");
        assert_eq!(reply, b"pong");
    }

    #[test]
    fn http_connect_proxy_refuses_other_hosts_and_methods_without_connecting_upstream() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let target = listener.local_addr().unwrap();
        let proxy = PinnedGitProxy::start(
            vec![target],
            ProxyMode::HttpConnect {
                expected_authority: "templates.example:443".to_string(),
            },
        )
        .unwrap();

        for request in [
            "CONNECT other.example:443 HTTP/1.1\r\nHost: other.example:443\r\n\r\n",
            "CONNECT templates.example:8443 HTTP/1.1\r\nHost: templates.example:8443\r\n\r\n",
            "GET http://templates.example/repo.git HTTP/1.1\r\nHost: templates.example\r\n\r\n",
        ] {
            let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
            client.write_all(request.as_bytes()).unwrap();
            let mut reply = String::new();
            client.read_to_string(&mut reply).unwrap();
            assert!(
                reply.starts_with("HTTP/1.1 403 Forbidden"),
                "expected 403 for {request:?}, got {reply:?}"
            );
        }

        drop(proxy);
        assert!(
            matches!(listener.accept(), Err(ref err) if err.kind() == io::ErrorKind::WouldBlock),
            "refused CONNECT requests must not connect upstream"
        );
    }

    #[test]
    fn http_connect_proxy_returns_502_when_no_checked_target_is_reachable() {
        let unused_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let closed_port = unused_listener.local_addr().unwrap();
        drop(unused_listener);

        let proxy = PinnedGitProxy::start(
            vec![closed_port],
            ProxyMode::HttpConnect {
                expected_authority: "templates.example:443".to_string(),
            },
        )
        .unwrap();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
        client
            .write_all(
                b"CONNECT templates.example:443 HTTP/1.1\r\nHost: templates.example:443\r\n\r\n",
            )
            .unwrap();
        let mut reply = String::new();
        client.read_to_string(&mut reply).unwrap();
        drop(proxy);

        assert!(
            reply.starts_with("HTTP/1.1 502 Bad Gateway"),
            "expected 502, got {reply:?}"
        );
    }

    #[test]
    fn read_and_rewrite_git_pkt_line_handles_eof_flush_invalid_and_truncated_headers() {
        let mut empty = io::Cursor::new(b"" as &[u8]);
        assert_eq!(
            read_and_rewrite_git_pkt_line(&mut empty, "templates.example").unwrap(),
            None
        );

        let mut flush = io::Cursor::new(b"0000" as &[u8]);
        assert_eq!(
            read_and_rewrite_git_pkt_line(&mut flush, "templates.example").unwrap(),
            Some(b"0000".to_vec())
        );

        let mut invalid = io::Cursor::new(b"zzzz" as &[u8]);
        assert_eq!(
            read_and_rewrite_git_pkt_line(&mut invalid, "templates.example").unwrap(),
            Some(b"zzzz".to_vec())
        );

        let mut truncated = io::Cursor::new(b"00" as &[u8]);
        assert!(read_and_rewrite_git_pkt_line(&mut truncated, "templates.example").is_err());
    }

    #[test]
    fn read_http_request_head_handles_eof_truncated_oversized_and_pipelined_data() {
        let mut empty = io::Cursor::new(b"" as &[u8]);
        assert_eq!(read_http_request_head(&mut empty).unwrap(), None);

        let mut truncated = io::Cursor::new(b"CONNECT templates.example:443 HTTP/1.1\r\n" as &[u8]);
        assert!(read_http_request_head(&mut truncated).is_err());

        let oversized_bytes = vec![b'a'; MAX_CONNECT_HEAD_BYTES + 16];
        let mut oversized = io::Cursor::new(oversized_bytes);
        assert!(read_http_request_head(&mut oversized).is_err());

        let mut pipelined =
            io::Cursor::new(b"CONNECT templates.example:443 HTTP/1.1\r\n\r\nextra" as &[u8]);
        let (head, leftover) = read_http_request_head(&mut pipelined).unwrap().unwrap();
        assert_eq!(head, b"CONNECT templates.example:443 HTTP/1.1\r\n\r\n");
        assert_eq!(leftover, b"extra");
    }

    #[test]
    fn authority_matches_and_connect_to_targets_handle_edge_cases() {
        assert!(!authority_matches(
            "templates.example",
            "templates.example:443"
        ));
        assert!(!authority_matches(
            "templates.example:443",
            "templates.example"
        ));
        assert!(connect_to_targets(&[]).is_err());

        let huge_payload = vec![b'a'; 0xffff];
        assert!(rewrite_git_pkt_line(&huge_payload, "templates.example").is_err());
    }

    #[test]
    fn dropping_proxy_does_not_hang_when_upstream_holds_connection_open() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let server = thread::spawn(move || {
            let (_held_stream, _) = listener.accept().unwrap();
            let _ = accepted_tx.send(());
            let _ = release_rx.recv();
        });

        let proxy = PinnedGitProxy::start(
            vec![target],
            ProxyMode::HttpConnect {
                expected_authority: "templates.example:443".to_string(),
            },
        )
        .unwrap();

        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, proxy.port())).unwrap();
        client
            .write_all(b"CONNECT templates.example:443 HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut response = [0u8; 64];
        let count = client.read(&mut response).unwrap();
        assert_eq!(
            &response[..count],
            b"HTTP/1.1 200 Connection Established\r\n\r\n"
        );
        accepted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("upstream must accept connection");
        drop(client);

        let started = std::time::Instant::now();
        drop(proxy);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "dropping proxy hung for {:?} while upstream stayed open",
            started.elapsed()
        );

        let _ = release_tx.send(());
        server.join().unwrap();
    }
}

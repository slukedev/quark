//! PROXY protocol version 2 (haproxy.org/download/2.9/doc/proxy-protocol.txt), for TCP proxies
//! that pass connections through untouched, such as Fly.io's: the proxy puts the client's
//! address in a small binary header before the client's first byte.
//!
//! Only connections from `listen.proxy_protocol` networks are read for one, so nobody else can
//! claim an address. From those networks a connection without the header (a health check from
//! the proxy's host) keeps its own address. Version 1, the text form, isn't read: it starts with
//! `PROXY`, which a plain HTTP request starting `PUT`/`POST` can't be told from early enough.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::turn::Cidr;

const SIGNATURE: [u8; 12] = *b"\r\n\r\n\0\r\nQUIT\n";
/// Addresses and TLVs. Fly sends none of the latter; anything this long is not a real header.
const MAX_BODY: usize = 512;
/// The proxy writes the header at once; this only bounds a client that sends nothing.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Connections from proxy networks waiting for their header, across listeners.
const MAX_PENDING: usize = 4096;

static PENDING: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_PENDING)));

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProxyError {
    #[error("the PROXY header's signature is wrong")]
    Signature,
    #[error("PROXY protocol version {0} isn't supported")]
    Version(u8),
    #[error("the PROXY header is too long")]
    TooLong,
    #[error("the PROXY header's addresses are cut short")]
    Short,
}

/// Whether connections from `peer` start with a header (when they have one at all).
pub fn from_proxy(nets: &[Cidr], peer: SocketAddr) -> bool {
    let ip = peer.ip().to_canonical();
    nets.iter().any(|n| n.contains(ip))
}

/// A place among the connections waiting for their header, so a flood through the proxy can't
/// pile up tasks. None when all are taken; the connection is then dropped.
pub fn pending() -> Option<OwnedSemaphorePermit> {
    PENDING.clone().try_acquire_owned().ok()
}

/// The client behind a connection from a proxy network: the header's source address, or
/// `peer` for a connection without a header or with a LOCAL one. None when the connection
/// should be dropped (a broken header, or nothing arrived in time).
pub async fn client_addr(tcp: &mut TcpStream, peer: SocketAddr) -> Option<SocketAddr> {
    match tokio::time::timeout(READ_TIMEOUT, read(tcp, peer)).await {
        Ok(Ok(addr)) => Some(addr),
        Ok(Err(e)) => {
            tracing::debug!(%peer, error = %e, "dropping a connection with a bad PROXY header");
            None
        }
        Err(_) => None,
    }
}

async fn read(tcp: &mut TcpStream, peer: SocketAddr) -> std::io::Result<SocketAddr> {
    let mut first = [0u8; 1];
    if tcp.peek(&mut first).await? == 0 || first[0] != SIGNATURE[0] {
        return Ok(peer);
    }
    let mut head = [0u8; 16];
    tcp.read_exact(&mut head).await?;
    let len = body_len(&head).map_err(invalid)?;
    let mut body = vec![0u8; len];
    tcp.read_exact(&mut body).await?;
    Ok(parse(&head, &body).map_err(invalid)?.unwrap_or(peer))
}

fn invalid(e: ProxyError) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
}

/// Checks the fixed 16 bytes and returns how many follow.
pub fn body_len(head: &[u8; 16]) -> Result<usize, ProxyError> {
    if head[..12] != SIGNATURE {
        return Err(ProxyError::Signature);
    }
    if head[12] >> 4 != 2 {
        return Err(ProxyError::Version(head[12] >> 4));
    }
    let len = usize::from(u16::from_be_bytes([head[14], head[15]]));
    if len > MAX_BODY {
        return Err(ProxyError::TooLong);
    }
    Ok(len)
}

/// The source address in a header, or None for LOCAL connections (the proxy's own, such as
/// health checks) and address families other than TCP over IPv4 or IPv6.
pub fn parse(head: &[u8; 16], body: &[u8]) -> Result<Option<SocketAddr>, ProxyError> {
    if head[12] & 0x0f != 0x1 {
        return Ok(None);
    }
    let port = |b: &[u8]| u16::from_be_bytes([b[0], b[1]]);
    match head[13] {
        0x11 => {
            let b = body.get(..12).ok_or(ProxyError::Short)?;
            let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
            Ok(Some(SocketAddr::new(IpAddr::V4(ip), port(&b[8..10]))))
        }
        0x21 => {
            let b = body.get(..36).ok_or(ProxyError::Short)?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&b[..16]);
            let ip = Ipv6Addr::from(octets).to_canonical();
            Ok(Some(SocketAddr::new(ip, port(&b[32..34]))))
        }
        _ => Ok(None),
    }
}

/// A PROXY v2 header for `src` to `dst`, for tests and tools.
pub fn header(src: SocketAddr, dst: SocketAddr) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    out.push(0x21);
    let mut body = Vec::new();
    match (src.ip(), dst.ip()) {
        (IpAddr::V4(s), IpAddr::V4(d)) => {
            out.push(0x11);
            body.extend_from_slice(&s.octets());
            body.extend_from_slice(&d.octets());
        }
        (s, d) => {
            out.push(0x21);
            let six = |ip: IpAddr| match ip {
                IpAddr::V4(v4) => v4.to_ipv6_mapped(),
                IpAddr::V6(v6) => v6,
            };
            body.extend_from_slice(&six(s).octets());
            body.extend_from_slice(&six(d).octets());
        }
    }
    body.extend_from_slice(&src.port().to_be_bytes());
    body.extend_from_slice(&dst.port().to_be_bytes());
    out.extend_from_slice(&u16::try_from(body.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    fn split(h: &[u8]) -> ([u8; 16], Vec<u8>) {
        let mut head = [0u8; 16];
        head.copy_from_slice(&h[..16]);
        (head, h[16..].to_vec())
    }

    #[test]
    fn headers_for_both_families_parse_back() {
        for (src, dst) in [("203.0.113.9:40000", "10.0.0.1:5222"), ("[2001:db8::7]:5555", "[2001:db8::1]:443")] {
            let (src, dst): (SocketAddr, SocketAddr) = (src.parse().unwrap(), dst.parse().unwrap());
            let (head, body) = split(&header(src, dst));
            assert_eq!(body_len(&head), Ok(body.len()));
            assert_eq!(parse(&head, &body), Ok(Some(src)));
        }
    }

    #[test]
    fn mapped_ipv4_sources_come_out_as_ipv4() {
        let src: SocketAddr = "198.51.100.4:1234".parse().unwrap();
        let (head, body) = split(&header(src, "[2001:db8::1]:443".parse().unwrap()));
        assert_eq!(head[13], 0x21);
        assert_eq!(parse(&head, &body), Ok(Some(src)));
    }

    #[test]
    fn local_commands_and_other_families_keep_the_tcp_address() {
        let (mut head, body) = split(&header("203.0.113.9:1".parse().unwrap(), "10.0.0.1:2".parse().unwrap()));
        head[12] = 0x20;
        assert_eq!(parse(&head, &body), Ok(None));
        head[12] = 0x21;
        head[13] = 0x12;
        assert_eq!(parse(&head, &body), Ok(None), "UDP over IPv4");
    }

    #[test]
    fn broken_headers_are_refused() {
        let (head, body) = split(&header("203.0.113.9:1".parse().unwrap(), "10.0.0.1:2".parse().unwrap()));
        let mut bad = head;
        bad[3] = b'x';
        assert_eq!(body_len(&bad), Err(ProxyError::Signature));
        let mut v1 = head;
        v1[12] = 0x11;
        assert_eq!(body_len(&v1), Err(ProxyError::Version(1)));
        let mut long = head;
        long[14..16].copy_from_slice(&600u16.to_be_bytes());
        assert_eq!(body_len(&long), Err(ProxyError::TooLong));
        assert_eq!(parse(&head, &body[..8]), Err(ProxyError::Short));
    }

    #[test]
    fn only_listed_networks_count_as_proxies() {
        let nets = ["172.16.0.0/16".parse::<Cidr>().unwrap()];
        assert!(from_proxy(&nets, "172.16.4.2:999".parse().unwrap()));
        assert!(from_proxy(&nets, "[::ffff:172.16.4.2]:999".parse().unwrap()), "dual-stack listeners see mapped addresses");
        assert!(!from_proxy(&nets, "172.19.0.2:999".parse().unwrap()));
        assert!(!from_proxy(&[], "172.16.4.2:999".parse().unwrap()));
    }

    async fn pair() -> (TcpStream, TcpStream, SocketAddr) {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let c = TcpStream::connect(l.local_addr().unwrap()).await.unwrap();
        let (s, peer) = l.accept().await.unwrap();
        (c, s, peer)
    }

    #[tokio::test]
    async fn the_header_is_consumed_and_the_client_bytes_follow() {
        let (mut c, mut s, peer) = pair().await;
        let client: SocketAddr = "203.0.113.50:61000".parse().unwrap();
        let mut bytes = header(client, "10.0.0.1:5222".parse().unwrap());
        bytes.extend_from_slice(b"<?xml version='1.0'?>");
        c.write_all(&bytes).await.unwrap();
        assert_eq!(client_addr(&mut s, peer).await, Some(client));
        let mut rest = [0u8; 5];
        s.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"<?xml");
    }

    #[tokio::test]
    async fn a_connection_without_a_header_keeps_its_address_and_bytes() {
        let (mut c, mut s, peer) = pair().await;
        c.write_all(b"GET /health HTTP/1.1\r\n\r\n").await.unwrap();
        assert_eq!(client_addr(&mut s, peer).await, Some(peer));
        let mut rest = [0u8; 4];
        s.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"GET ");
    }

    #[tokio::test]
    async fn a_forged_or_cut_header_drops_the_connection() {
        let (mut c, mut s, peer) = pair().await;
        c.write_all(b"\r\n\r\n\0\r\nQUIX\n\x21\x11\x00\x0c").await.unwrap();
        assert_eq!(client_addr(&mut s, peer).await, None);
        let (mut c, mut s, peer) = pair().await;
        let h = header("203.0.113.50:1".parse().unwrap(), "10.0.0.1:2".parse().unwrap());
        c.write_all(&h[..20]).await.unwrap();
        drop(c);
        assert_eq!(client_addr(&mut s, peer).await, None);
    }
}

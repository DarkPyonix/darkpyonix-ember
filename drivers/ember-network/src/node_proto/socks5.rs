//! The SOCKS5 values of the node's `/egress` stream (SPEC FR-R1, RFC 1928) and the small SOCKS5
//! client that speaks them.
//!
//! One `/egress` WebSocket carries a raw SOCKS5 byte stream. The node runs the SOCKS5 server
//! side; the server's proxy and the tests run [`client_connect`]. They came from ember-node's
//! `egress` module in #1182, which re-exports them.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{bail, ensure};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// How long one outbound connection attempt may take.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a client may take for the SOCKS5 handshake.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

pub const SOCKS_VERSION: u8 = 5;
pub const METHOD_NO_AUTH: u8 = 0x00;
pub const METHOD_USER_PASS: u8 = 0x02;
pub const METHOD_NONE_ACCEPTABLE: u8 = 0xFF;
pub const CMD_CONNECT: u8 = 0x01;
pub const ATYP_IPV4: u8 = 0x01;
pub const ATYP_DOMAIN: u8 = 0x03;
pub const ATYP_IPV6: u8 = 0x04;

/// SOCKS5 reply codes (RFC 1928 §6).
pub mod reply {
    pub const SUCCEEDED: u8 = 0x00;
    pub const GENERAL_FAILURE: u8 = 0x01;
    pub const NOT_ALLOWED: u8 = 0x02;
    pub const NETWORK_UNREACHABLE: u8 = 0x03;
    pub const HOST_UNREACHABLE: u8 = 0x04;
    pub const CONNECTION_REFUSED: u8 = 0x05;
    pub const TTL_EXPIRED: u8 = 0x06;
    pub const COMMAND_NOT_SUPPORTED: u8 = 0x07;
    pub const ADDRESS_TYPE_NOT_SUPPORTED: u8 = 0x08;
}

/// A CONNECT destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Ip(SocketAddr),
    Domain(String, u16),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Ip(a) => write!(f, "{a}"),
            Target::Domain(h, p) => write!(f, "{h}:{p}"),
        }
    }
}

/// Perform a no-auth (or, with `password`, RFC 1929) SOCKS5 CONNECT on `s`. Returns the reply
/// code (`0` = succeeded); on success `s` is then connected to the target.
pub async fn client_connect<S>(s: &mut S, target: &Target, password: Option<&str>) -> anyhow::Result<u8>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let method = if password.is_some() { METHOD_USER_PASS } else { METHOD_NO_AUTH };
    s.write_all(&[SOCKS_VERSION, 1, method]).await?;
    let mut resp = [0u8; 2];
    s.read_exact(&mut resp).await?;
    ensure!(resp[0] == SOCKS_VERSION, "bad version {}", resp[0]);
    ensure!(resp[1] == method, "server chose method {:#04x}", resp[1]);
    if let Some(p) = password {
        let mut m = vec![0x01, 1, b'u', p.len() as u8];
        m.extend_from_slice(p.as_bytes());
        s.write_all(&m).await?;
        let mut r = [0u8; 2];
        s.read_exact(&mut r).await?;
        ensure!(r[1] == 0, "authentication refused");
    }
    let mut req = vec![SOCKS_VERSION, CMD_CONNECT, 0];
    match target {
        Target::Ip(SocketAddr::V4(a)) => {
            req.push(ATYP_IPV4);
            req.extend_from_slice(&a.ip().octets());
            req.extend_from_slice(&a.port().to_be_bytes());
        }
        Target::Ip(SocketAddr::V6(a)) => {
            req.push(ATYP_IPV6);
            req.extend_from_slice(&a.ip().octets());
            req.extend_from_slice(&a.port().to_be_bytes());
        }
        Target::Domain(h, p) => {
            req.push(ATYP_DOMAIN);
            req.push(h.len() as u8);
            req.extend_from_slice(h.as_bytes());
            req.extend_from_slice(&p.to_be_bytes());
        }
    }
    s.write_all(&req).await?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await?;
    let rest = match head[3] {
        ATYP_IPV4 => 4 + 2,
        ATYP_IPV6 => 16 + 2,
        ATYP_DOMAIN => s.read_u8().await? as usize + 2,
        other => bail!("bad reply address type {other}"),
    };
    let mut skip = vec![0u8; rest];
    s.read_exact(&mut skip).await?;
    Ok(head[1])
}

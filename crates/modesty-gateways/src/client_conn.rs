//! Which account is on the other end of a connection.
//!
//! `127.0.0.1` says a caller is on this machine, not whose program it is: every account
//! here can reach the gateway's port. The kernel records which account opened each socket
//! and lists it in `/proc/net/tcp` and `/proc/net/tcp6`, so this module looks it up there.

use axum::{
    extract::connect_info::{ConnectInfo, Connected},
    http::Extensions,
    serve::IncomingStream,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

/// The `st` value of an established connection.
const ESTABLISHED: &str = "01";
/// Shown instead of accounts that don't exist in this user namespace.
const OVERFLOW_UID: u32 = 65534;

/// Both ends of an accepted connection. `serve_web` attaches one to every request.
#[derive(Clone, Debug)]
pub(crate) struct ClientConn {
    peer: SocketAddr,
    local: Option<SocketAddr>,
    owner: Arc<OnceLock<Option<u32>>>,
}

impl ClientConn {
    pub(crate) fn new(peer: SocketAddr, local: Option<SocketAddr>) -> Self {
        Self {
            peer,
            local,
            owner: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn from_account(peer: &str, uid: Option<u32>) -> Self {
        let conn = Self::new(peer.parse().unwrap(), None);
        conn.owner.set(uid).unwrap();
        conn
    }

    /// `None` for requests that never crossed a socket, such as those from the relay tunnel.
    pub(crate) fn of(extensions: &Extensions) -> Option<&Self> {
        extensions.get::<ConnectInfo<Self>>().map(|c| &c.0)
    }

    pub(crate) fn peer_ip(&self) -> IpAddr {
        self.peer.ip().to_canonical()
    }

    /// The account that opened this connection, if it is on this machine and the kernel
    /// lists it. Looked up once: a connection keeps its owner for life.
    pub(crate) fn owner_uid(&self) -> Option<u32> {
        *self.owner.get_or_init(|| {
            if !cfg!(target_os = "linux") || !self.peer_ip().is_loopback() {
                return None;
            }
            let server = self.local?;
            [("/proc/net/tcp", false), ("/proc/net/tcp6", true)]
                .into_iter()
                .find_map(|(path, v6)| {
                    let table = std::fs::read_to_string(path).ok()?;
                    owner_in_table(&table, v6, self.peer, server)
                })
        })
    }

    /// Whether the caller runs as the same account as this gateway.
    pub(crate) fn is_own_account(&self) -> bool {
        matches!(
            (self.owner_uid(), own_uid()),
            (Some(theirs), Some(ours)) if theirs == ours && ours != OVERFLOW_UID
        )
    }
}

impl Connected<IncomingStream<'_, tokio::net::TcpListener>> for ClientConn {
    fn connect_info(stream: IncomingStream<'_, tokio::net::TcpListener>) -> Self {
        Self::new(*stream.remote_addr(), stream.io().local_addr().ok())
    }
}

/// The effective uid of this process.
pub(crate) fn own_uid() -> Option<u32> {
    static UID: OnceLock<Option<u32>> = OnceLock::new();
    *UID.get_or_init(|| {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let ids = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
        ids.split_whitespace().nth(1)?.parse().ok()
    })
}

/// Find the client's end of the connection in a kernel socket table. Both addresses must
/// match, because one client port can be in use towards several servers at once.
fn owner_in_table(table: &str, v6: bool, client: SocketAddr, server: SocketAddr) -> Option<u32> {
    table.lines().skip(1).find_map(|line| {
        let mut cols = line.split_whitespace();
        let local = cols.nth(1)?;
        let remote = cols.next()?;
        let state = cols.next()?;
        let uid = cols.nth(3)?;
        (state == ESTABLISHED
            && parse_addr(local, v6)? == canonical(client)
            && parse_addr(remote, v6)? == canonical(server))
        .then(|| uid.parse().ok())?
    })
}

fn canonical(addr: SocketAddr) -> (IpAddr, u16) {
    (addr.ip().to_canonical(), addr.port())
}

/// Addresses are printed as 32-bit words in this machine's byte order; ports are not.
fn parse_addr(raw: &str, v6: bool) -> Option<(IpAddr, u16)> {
    let (ip, port) = raw.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let word = |i: usize| {
        let hex = ip.get(i * 8..(i + 1) * 8)?;
        Some(u32::from_str_radix(hex, 16).ok()?.to_ne_bytes())
    };
    let ip = if v6 {
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice([word(0)?, word(1)?, word(2)?, word(3)?].as_flattened());
        IpAddr::V6(Ipv6Addr::from(bytes))
    } else {
        IpAddr::V4(Ipv4Addr::from(word(0)?))
    };
    Some((ip.to_canonical(), port))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

    fn v4_word(ip: [u8; 4]) -> String {
        format!("{:08X}", u32::from_ne_bytes(ip))
    }

    fn row(local: (&str, u16), remote: (&str, u16), state: &str, uid: u32) -> String {
        format!(
            "   0: {}:{:04X} {}:{:04X} {state} 00000000:00000000 00:00000000 00000000 {uid:>5}        0 12345 1\n",
            local.0, local.1, remote.0, remote.1
        )
    }

    #[test]
    fn finds_the_clients_end_and_nobody_elses() {
        let lo = v4_word([127, 0, 0, 1]);
        let lo = lo.as_str();
        let client: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        let server: SocketAddr = "127.0.0.1:8790".parse().unwrap();
        let table = [
            HEADER.to_string(),
            row((lo, 8790), (lo, 50000), "01", 1000), // the gateway's own end
            row((lo, 50000), (lo, 9999), "01", 1000), // same client port, another server
            row((lo, 50000), (lo, 8790), "01", 1007),
        ]
        .concat();
        assert_eq!(owner_in_table(&table, false, client, server), Some(1007));

        // A closed connection is listed under root, whoever opened it.
        let closed = [HEADER, &row((lo, 50000), (lo, 8790), "06", 0)].concat();
        assert_eq!(owner_in_table(&closed, false, client, server), None);
        assert_eq!(owner_in_table(HEADER, false, client, server), None);
        assert_eq!(owner_in_table("", false, client, server), None);
    }

    #[test]
    fn matches_ipv4_callers_on_a_dual_stack_listener() {
        let mapped = format!(
            "{}{}{}{}",
            v4_word([0; 4]),
            v4_word([0; 4]),
            v4_word([0, 0, 0xff, 0xff]),
            v4_word([127, 0, 0, 1])
        );
        let table = [HEADER, &row((&mapped, 50000), (&mapped, 8790), "01", 1007)].concat();
        let client: SocketAddr = "[::ffff:127.0.0.1]:50000".parse().unwrap();
        let server: SocketAddr = "[::ffff:127.0.0.1]:8790".parse().unwrap();
        assert_eq!(owner_in_table(&table, true, client, server), Some(1007));
    }

    #[test]
    fn recognizes_a_real_connection_from_this_process() {
        for bind in ["127.0.0.1:0", "[::1]:0"] {
            let Ok(listener) = std::net::TcpListener::bind(bind) else {
                continue; // no IPv6 here
            };
            let _client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (accepted, peer) = listener.accept().unwrap();
            let conn = ClientConn::new(peer, accepted.local_addr().ok());
            assert_eq!(conn.owner_uid(), own_uid());
            assert!(conn.is_own_account());
        }
        let remote = ClientConn::new("100.64.0.9:50000".parse().unwrap(), None);
        assert!(!remote.is_own_account());
    }
}

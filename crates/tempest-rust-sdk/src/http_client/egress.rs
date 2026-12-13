//! Egress policy for requests to destinations someone else chose.
//!
//! Port of `tempest_fastapi_sdk.utils._egress` plus the destination check
//! the Python callers repeat (`ContentExtractor._pin_destination`,
//! `WebPushDispatcher._pin_destination`). [`is_public_address`] decides
//! what "public" means; [`EgressGuard`] applies it to a URL and, plugged
//! into the HTTP client as its DNS resolver, to every connection.

use std::error::Error;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

use reqwest::Url;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::core::{BoxError, BoxFuture};

/// Async hostname → addresses lookup: Python's `Resolver`.
///
/// The Python type returns strings, which may carry an IPv6 zone id; the
/// Rust one returns [`IpAddr`], which has none.
pub type Resolver =
    Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<IpAddr>, BoxError>> + Send + Sync>;

/// The system resolver (`getaddrinfo`, through tokio): Python's
/// `system_resolver`.
#[must_use]
pub fn system_resolver() -> Resolver {
    Arc::new(|host: String| {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host.as_str(), 0)).await?;
            Ok(addresses.map(|address: SocketAddr| address.ip()).collect())
        })
    })
}

/// IPv4 blocks that are not globally reachable, from Python 3.13's
/// `ipaddress._IPv4Constants._private_networks`, as (network, prefix).
const IPV4_PRIVATE: [(u32, u32); 14] = [
    (0x0000_0000, 8),
    (0x0a00_0000, 8),
    (0x7f00_0000, 8),
    (0xa9fe_0000, 16),
    (0xac10_0000, 12),
    (0xc000_0000, 24),
    (0xc000_00aa, 31),
    (0xc000_0200, 24),
    (0xc0a8_0000, 16),
    (0xc612_0000, 15),
    (0xc633_6400, 24),
    (0xcb00_7100, 24),
    (0xf000_0000, 4),
    (0xffff_ffff, 32),
];

/// The exceptions to [`IPV4_PRIVATE`]: `192.0.0.9/32` and `192.0.0.10/32`.
const IPV4_PRIVATE_EXCEPTIONS: [(u32, u32); 2] = [(0xc000_0009, 32), (0xc000_000a, 32)];

/// `100.64.0.0/10` (shared address space, CGNAT): neither private nor
/// global for Python.
const IPV4_SHARED: (u32, u32) = (0x6440_0000, 10);

/// `224.0.0.0/4`.
const IPV4_MULTICAST: (u32, u32) = (0xe000_0000, 4);

/// IPv6 blocks that are not globally reachable, from Python 3.13's
/// `ipaddress._IPv6Constants._private_networks`.
const IPV6_PRIVATE: [(u128, u32); 11] = [
    (1, 128),
    (0, 128),
    (0xffff_0000_0000, 96),
    (0x0064_ff9b_0001 << 80, 48),
    (0x0100 << 112, 64),
    (0x2001 << 112, 23),
    (0x2001_0db8 << 96, 32),
    (0x2002 << 112, 16),
    (0x3fff << 112, 20),
    (0xfc00 << 112, 7),
    (0xfe80 << 112, 10),
];

/// The exceptions to [`IPV6_PRIVATE`].
const IPV6_PRIVATE_EXCEPTIONS: [(u128, u32); 6] = [
    ((0x2001_0001 << 96) | 1, 128),
    ((0x2001_0001 << 96) | 2, 128),
    (0x2001_0003 << 96, 32),
    (0x2001_0004_0112 << 80, 48),
    (0x2001_0020 << 96, 28),
    (0x2001_0030 << 96, 28),
];

/// `ff00::/8`.
const IPV6_MULTICAST: (u128, u32) = (0xff << 120, 8);

/// `64:ff9b::/96` (RFC 6052 NAT64 well-known prefix).
const IPV6_NAT64: (u128, u32) = (0x0064_ff9b << 96, 96);

/// `::/96` (deprecated IPv4-compatible IPv6 block, RFC 4291).
const IPV6_IPV4_COMPATIBLE: (u128, u32) = (0, 96);

/// `fec0::/10` (deprecated IPv6 site-local block, RFC 3879).
const IPV6_SITE_LOCAL: (u128, u32) = (0xfec0 << 112, 10);

fn in_v4(address: u32, (network, prefix): (u32, u32)) -> bool {
    let mask: u32 = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
    address & mask == network & mask
}

fn in_v6(address: u128, (network, prefix): (u128, u32)) -> bool {
    let mask: u128 = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
    address & mask == network & mask
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let bits: u32 = address.to_bits();
    let private: bool = IPV4_PRIVATE.iter().any(|net| in_v4(bits, *net))
        && !IPV4_PRIVATE_EXCEPTIONS.iter().any(|net| in_v4(bits, *net));
    !private && !in_v4(bits, IPV4_SHARED) && !in_v4(bits, IPV4_MULTICAST)
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    let bits: u128 = address.to_bits();
    if in_v6(bits, IPV6_NAT64) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "RFC 6052 embeds the IPv4 address in the low 32 bits"
        )]
        return is_public_v4(Ipv4Addr::from(bits as u32));
    }
    if in_v6(bits, IPV6_IPV4_COMPATIBLE) || in_v6(bits, IPV6_SITE_LOCAL) {
        return false;
    }
    let private: bool = IPV6_PRIVATE.iter().any(|net| in_v6(bits, *net))
        && !IPV6_PRIVATE_EXCEPTIONS.iter().any(|net| in_v6(bits, *net));
    !private && !in_v6(bits, IPV6_MULTICAST)
}

/// Whether `address` is a globally routable unicast IP.
///
/// Python's `is_public_address`: refuses loopback, private (RFC 1918, ULA),
/// link-local (with the `169.254.169.254` metadata endpoint), shared
/// (CGNAT), documentation, benchmarking, reserved, unspecified, multicast,
/// deprecated IPv4-compatible (`::/96`), and deprecated site-local
/// (`fec0::/10`) addresses. IPv4-mapped IPv6 (`::ffff:127.0.0.1`) and NAT64
/// well-known prefix (`64:ff9b::/96`) addresses are judged by the embedded
/// IPv4 address.
#[must_use]
pub fn is_public_ip(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

/// [`is_public_ip`] on text: Python's `is_public_address`. An IPv6 zone id
/// (`fe80::1%eth0`) is ignored.
///
/// # Errors
///
/// [`AddressParseError`] when the text before any `%` is not an IP
/// address: Python's `ValueError`.
pub fn is_public_address(address: &str) -> Result<bool, AddressParseError> {
    let bare: &str = address.split('%').next().unwrap_or_default();
    bare.parse::<IpAddr>()
        .map(is_public_ip)
        .map_err(|_| AddressParseError(address.to_owned()))
}

/// The text given to [`is_public_address`] is not an IP address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddressParseError(pub String);

impl fmt::Display for AddressParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} does not appear to be an IPv4 or IPv6 address",
            crate::python::repr_str(&self.0)
        )
    }
}

impl Error for AddressParseError {}

/// A destination the egress policy refuses: a scheme other than
/// `http`/`https`, no host, or an address that is not public.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedDestinationError {
    /// The refused URL, or the host name when the refusal came from the
    /// resolver.
    pub destination: String,
}

impl fmt::Display for BlockedDestinationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "destination not allowed: {}", self.destination)
    }
}

impl Error for BlockedDestinationError {}

/// The constructor arguments of [`EgressGuard`].
#[derive(Clone)]
pub struct EgressGuardOptions {
    /// Skip the address check, keeping only the scheme check: for a client
    /// that must reach intranet hosts and never sees an attacker-chosen URL.
    pub allow_private_networks: bool,
    /// Lookup used by the address check. [`system_resolver`] by default.
    pub resolver: Resolver,
}

impl Default for EgressGuardOptions {
    fn default() -> Self {
        Self {
            allow_private_networks: false,
            resolver: system_resolver(),
        }
    }
}

impl fmt::Debug for EgressGuardOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EgressGuardOptions")
            .field("allow_private_networks", &self.allow_private_networks)
            .finish_non_exhaustive()
    }
}

/// Refuses destinations inside the server's own network.
///
/// [`pin_destination`](Self::pin_destination) is the check the Python SDK
/// runs before each untrusted fetch. As a [`Resolve`], the guard is also the
/// DNS resolver of a `reqwest` client ([`HttpClientOptions::egress`](super::HttpClientOptions::egress)
/// and the webhook sender install it): every connection then goes to an
/// address the guard just validated, from the same answer, so a DNS reply
/// that changes between the check and the connection (DNS rebinding) never
/// reaches a socket, and TLS still validates the certificate against the
/// host name.
#[derive(Clone)]
pub struct EgressGuard {
    allow_private_networks: bool,
    resolver: Resolver,
}

impl fmt::Debug for EgressGuard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EgressGuard")
            .field("allow_private_networks", &self.allow_private_networks)
            .finish_non_exhaustive()
    }
}

impl Default for EgressGuard {
    fn default() -> Self {
        Self::new(EgressGuardOptions::default())
    }
}

impl EgressGuard {
    /// A guard configured by `options`.
    #[must_use]
    pub fn new(options: EgressGuardOptions) -> Self {
        Self {
            allow_private_networks: options.allow_private_networks,
            resolver: options.resolver,
        }
    }

    /// Whether the address check is off.
    #[must_use]
    pub fn allow_private_networks(&self) -> bool {
        self.allow_private_networks
    }

    /// Refuse a disallowed URL and return the address to connect to.
    ///
    /// `None` when the URL goes out unchanged: private networks are allowed,
    /// or the host is a public IP literal. For a host name, the first
    /// address of a lookup in which **every** address is public.
    ///
    /// # Errors
    ///
    /// [`BlockedDestinationError`] when the scheme is not `http`/`https`,
    /// there is no host, or (unless private networks are allowed) the IP
    /// literal or any resolved address is not public, or the name resolves
    /// to nothing.
    pub async fn pin_destination(
        &self,
        url: &Url,
    ) -> Result<Option<IpAddr>, BlockedDestinationError> {
        let blocked = || BlockedDestinationError {
            destination: url.to_string(),
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Err(blocked());
        }
        let host: Host<'_> = url_host(url).ok_or_else(blocked)?;
        if self.allow_private_networks {
            return Ok(None);
        }
        let name: &str = match host {
            Host::Ipv4(address) => {
                return if is_public_v4(address) {
                    Ok(None)
                } else {
                    Err(blocked())
                };
            }
            Host::Ipv6(address) => {
                return if is_public_v6(address) {
                    Ok(None)
                } else {
                    Err(blocked())
                };
            }
            Host::Domain(name) => name,
        };
        let addresses: Vec<IpAddr> = (self.resolver)(name.to_owned())
            .await
            .map_err(|_| blocked())?;
        if addresses.is_empty() || !addresses.iter().all(|address| is_public_ip(*address)) {
            return Err(blocked());
        }
        Ok(addresses.first().copied())
    }

    /// The part of [`pin_destination`](Self::pin_destination) a connection
    /// through this guard does not repeat: the scheme, and an IP literal,
    /// which `reqwest` connects to without asking the resolver.
    pub(crate) fn check_literal(&self, url: &Url) -> Result<(), BlockedDestinationError> {
        let blocked = || BlockedDestinationError {
            destination: url.to_string(),
        };
        if !matches!(url.scheme(), "http" | "https") {
            return Err(blocked());
        }
        let host: Host<'_> = url_host(url).ok_or_else(blocked)?;
        let public: bool = match host {
            Host::Ipv4(address) => is_public_v4(address),
            Host::Ipv6(address) => is_public_v6(address),
            Host::Domain(_) => true,
        };
        if public || self.allow_private_networks {
            Ok(())
        } else {
            Err(blocked())
        }
    }
}

impl Resolve for EgressGuard {
    fn resolve(&self, name: Name) -> Resolving {
        let resolver: Resolver = Arc::clone(&self.resolver);
        let allow_private_networks: bool = self.allow_private_networks;
        let host: String = name.as_str().to_owned();
        Box::pin(async move {
            let addresses: Vec<IpAddr> = resolver(host.clone()).await?;
            if !allow_private_networks
                && (addresses.is_empty() || !addresses.iter().all(|address| is_public_ip(*address)))
            {
                return Err(Box::new(BlockedDestinationError { destination: host }) as BoxError);
            }
            let sockets: Addrs = Box::new(
                addresses
                    .into_iter()
                    .map(|address: IpAddr| SocketAddr::new(address, 0)),
            );
            Ok(sockets)
        })
    }
}

/// The host of a URL: an IP literal or a name.
pub(crate) enum Host<'a> {
    /// An IPv4 literal, which the URL parser already normalized.
    Ipv4(Ipv4Addr),
    /// An IPv6 literal, written in brackets in the URL.
    Ipv6(Ipv6Addr),
    /// A host name, lower case and IDNA-encoded.
    Domain(&'a str),
}

/// The host of `url`, or `None` when it has none.
pub(crate) fn url_host(url: &Url) -> Option<Host<'_>> {
    let host: &str = url.host_str().filter(|host| !host.is_empty())?;
    if let Some(inner) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return inner.parse::<Ipv6Addr>().ok().map(Host::Ipv6);
    }
    Some(
        host.parse::<Ipv4Addr>()
            .map_or(Host::Domain(host), Host::Ipv4),
    )
}

/// The [`BlockedDestinationError`] somewhere in `error`'s source chain.
pub(crate) fn blocked_in(error: &(dyn Error + 'static)) -> Option<BlockedDestinationError> {
    let mut current: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(candidate) = current {
        if let Some(blocked) = candidate.downcast_ref::<BlockedDestinationError>() {
            return Some(blocked.clone());
        }
        current = candidate.source();
    }
    None
}

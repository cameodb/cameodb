//! The addresses a node listens on for the other nodes of its cluster.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};

use anyhow::{Context, Result};
use libp2p::Multiaddr;
use libp2p::multiaddr::Protocol;

/// The addresses to listen on: `bind_address`, and every one of `more`, `[network.cluster]
/// listen_addrs`.
///
/// Each is an IP address or a host name, alone or with a port of its own, or a multiaddress. A name
/// stands for the IPv4 address it has here, else for its IPv6 one. `::` is every interface, over
/// IPv4 as well, as it is for the HTTP port: a cluster socket is for one of the two.
///
/// One that cannot be used is an error. Listening on every interface in its place would open the
/// port to networks it was meant to be closed to.
pub fn listen_addresses(bind_address: &str, more: &[String], port: u16) -> Result<Vec<Multiaddr>> {
    let mut addresses = Vec::new();
    for (setting, entry) in std::iter::once(("bind_address", bind_address))
        .chain(more.iter().map(|entry| ("listen_addrs", entry.as_str())))
    {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let found = addresses_of(entry, port)
            .with_context(|| format!("[network.cluster] {setting}: cannot listen on '{entry}'"))?;
        for address in found {
            if !addresses.contains(&address) {
                addresses.push(address);
            }
        }
    }
    if addresses.is_empty() {
        addresses.push(tcp_address(Ipv4Addr::UNSPECIFIED.into(), port));
    }
    Ok(addresses)
}

fn addresses_of(entry: &str, port: u16) -> Result<Vec<Multiaddr>> {
    if entry.starts_with('/') {
        let address: Multiaddr = entry.parse()?;
        let mut parts = address.iter();
        return match (parts.next(), parts.next()) {
            (
                Some(Protocol::Dns(name) | Protocol::Dns4(name) | Protocol::Dns6(name)),
                Some(Protocol::Tcp(port)),
            ) => Ok(vec![tcp_address(ip_of(&name, port)?, port)]),
            _ => Ok(vec![address]),
        };
    }
    let bare = entry.trim_start_matches('[').trim_end_matches(']');
    let (ip, port) = if let Ok(ip) = bare.parse() {
        (ip, port)
    } else if let Some((host, own_port)) = entry.rsplit_once(':') {
        let port = own_port
            .parse()
            .with_context(|| format!("'{own_port}' is not a port"))?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        (ip_of(host, port)?, port)
    } else {
        (ip_of(entry, port)?, port)
    };
    let mut addresses = vec![tcp_address(ip, port)];
    if ip == IpAddr::from(Ipv6Addr::UNSPECIFIED) {
        addresses.push(tcp_address(Ipv4Addr::UNSPECIFIED.into(), port));
    }
    Ok(addresses)
}

fn ip_of(host: &str, port: u16) -> Result<IpAddr> {
    let found: Vec<IpAddr> = (host, port)
        .to_socket_addrs()?
        .map(|address| address.ip())
        .collect();
    let preferred = found.iter().find(|ip| ip.is_ipv4()).or(found.first());
    preferred.copied().context("the name has no address")
}

fn tcp_address(ip: IpAddr, port: u16) -> Multiaddr {
    Multiaddr::from(ip).with(Protocol::Tcp(port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listens_on(bind_address: &str, more: &[&str]) -> Vec<String> {
        let more: Vec<String> = more.iter().map(|entry| entry.to_string()).collect();
        let addresses = listen_addresses(bind_address, &more, 9580).expect("usable");
        addresses.iter().map(Multiaddr::to_string).collect()
    }

    #[test]
    fn a_node_listens_on_every_address_it_is_given() {
        assert_eq!(listens_on("", &[]), ["/ip4/0.0.0.0/tcp/9580"]);
        assert_eq!(listens_on("10.0.0.5", &[]), ["/ip4/10.0.0.5/tcp/9580"]);
        assert_eq!(listens_on("", &["10.0.0.5"]), ["/ip4/10.0.0.5/tcp/9580"]);
        assert_eq!(
            listens_on(
                "10.0.0.5",
                &["10.1.0.5:9700", "/ip6/fd00::5/tcp/9580", "10.0.0.5:9580"]
            ),
            [
                "/ip4/10.0.0.5/tcp/9580",
                "/ip4/10.1.0.5/tcp/9700",
                "/ip6/fd00::5/tcp/9580"
            ]
        );
        assert_eq!(listens_on("localhost", &[]), ["/ip4/127.0.0.1/tcp/9580"]);
        assert_eq!(
            listens_on("/dns4/localhost/tcp/9700", &[]),
            ["/ip4/127.0.0.1/tcp/9700"]
        );
    }

    /// Its colons were taken for the one before a port, and the node listened on every IPv4
    /// interface instead.
    #[test]
    fn an_ipv6_address_is_read_with_and_without_brackets_and_port() {
        assert_eq!(listens_on("fd00::5", &[]), ["/ip6/fd00::5/tcp/9580"]);
        assert_eq!(listens_on("[fd00::5]", &[]), ["/ip6/fd00::5/tcp/9580"]);
        assert_eq!(listens_on("[fd00::5]:9700", &[]), ["/ip6/fd00::5/tcp/9700"]);
        assert_eq!(
            listens_on("::", &["0.0.0.0"]),
            ["/ip6/::/tcp/9580", "/ip4/0.0.0.0/tcp/9580"]
        );
    }

    #[test]
    fn an_address_that_cannot_be_used_is_refused_by_name() {
        for (bind_address, more, named) in [
            ("/ip4/10.0.0.5:9580", "", "bind_address"),
            ("0.0.0.0", "10.0.0.5:port", "listen_addrs"),
            ("0.0.0.0", "/ip4/10.0.0.5/tcp", "listen_addrs"),
        ] {
            let refused = listen_addresses(bind_address, &[more.to_string()], 9580)
                .expect_err("not usable")
                .to_string();
            assert!(refused.contains(named), "{refused}");
        }
    }
}

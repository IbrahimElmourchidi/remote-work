//! Small networking helpers.

use std::net::{IpAddr, Ipv4Addr};

/// The LAN IPv4 the phone should use, preferring private addresses.
pub fn lan_ip() -> Option<Ipv4Addr> {
    let ips = local_ipv4s();
    ips.iter().copied().find(|ip| ip.is_private()).or_else(|| ips.first().copied())
}

pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    let mut v: Vec<Ipv4Addr> = local_ip_address::list_afinet_netifas()
        .map(|ifs| {
            ifs.into_iter()
                .filter_map(|(_, ip)| match ip {
                    IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => Some(v4),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    // Put the address of the default route first.
    if let Ok(IpAddr::V4(primary)) = local_ip_address::local_ip() {
        v.retain(|ip| *ip != primary);
        v.insert(0, primary);
    }
    v.dedup();
    v
}

/// True when `ip` belongs to this machine (a connection from ourselves).
pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => local_ipv4s().contains(&v4),
        IpAddr::V6(_) => false,
    }
}

/// Whether the port can be bound right now on all interfaces.
pub fn port_free(port: u16) -> bool {
    std::net::TcpListener::bind(("0.0.0.0", port)).is_ok()
}

/// First free port at or after `start`.
pub fn find_free_port(start: u16) -> Option<u16> {
    (start..start.saturating_add(200)).find(|p| port_free(*p))
}

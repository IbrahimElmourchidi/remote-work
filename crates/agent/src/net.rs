//! Small networking helpers.

use std::net::{IpAddr, Ipv4Addr};

/// The LAN IPv4 the phone should use, preferring private addresses.
pub fn lan_ip() -> Option<Ipv4Addr> {
    let ips = local_ipv4s();
    ips.iter().copied().find(|ip| ip.is_private()).or_else(|| ips.first().copied())
}

pub fn local_ipv4s() -> Vec<Ipv4Addr> {
    ipv4s(|_| true)
}

/// Where a phone may reach this computer, best first. Docker alone can add dozens
/// of addresses that lead nowhere, and a phone would try them one by one.
pub fn phone_ipv4s() -> Vec<Ipv4Addr> {
    ipv4s(|name| !is_virtual(name))
}

fn ipv4s(wanted: impl Fn(&str) -> bool) -> Vec<Ipv4Addr> {
    let mut v: Vec<Ipv4Addr> = local_ip_address::list_afinet_netifas()
        .map(|ifs| {
            ifs.into_iter()
                .filter_map(|(name, ip)| match ip {
                    IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() && wanted(&name) => Some(v4),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    // Put the address of the default route first, even that of a bridge: it is
    // the one in use.
    if let Ok(IpAddr::V4(primary)) = local_ip_address::local_ip() {
        v.retain(|ip| *ip != primary);
        v.insert(0, primary);
    }
    v.dedup();
    v
}

/// Whether a network card, by its name, only leads to containers and virtual
/// machines on this computer.
pub fn is_virtual(name: &str) -> bool {
    ["docker", "veth", "br-", "virbr", "vmnet", "vboxnet", "lxcbr", "lxdbr", "podman", "cni"].iter().any(|p| name.starts_with(p))
        || ["vEthernet", "VirtualBox", "VMware"].iter().any(|p| name.contains(p))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_of_containers_are_told_from_real_ones() {
        for name in ["docker0", "br-1e81ad659583", "veth4838228", "virbr0", "vEthernet (WSL)", "VirtualBox Host-Only Network"] {
            assert!(is_virtual(name), "{name}");
        }
        for name in ["wlan0", "eth0", "enp3s0", "br0", "bridge0", "en0", "Wi-Fi", "Ethernet 2", "tailscale0"] {
            assert!(!is_virtual(name), "{name}");
        }
    }

    #[test]
    fn the_address_in_use_comes_first() {
        let Some(first) = phone_ipv4s().first().copied() else { return };
        assert_eq!(local_ipv4s().first(), Some(&first));
    }
}

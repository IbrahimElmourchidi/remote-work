//! Advertises the agent on the LAN via mDNS / DNS-SD (Bonjour), so the phone
//! can list nearby computers without typing an IP.

use mdns_sd::{IfKind, IfPredicate, ServiceDaemon, ServiceInfo};

use crate::config::Config;

/// Keep the returned daemon alive for as long as the agent should be visible.
pub fn advertise(cfg: &Config) -> anyhow::Result<ServiceDaemon> {
    let daemon = ServiceDaemon::new()?;
    // Phones would try every address announced: only those that lead here, and
    // no IPv6, on which the agent does not listen.
    let in_use = local_ip_address::local_ip().ok();
    daemon.disable_interface(IfKind::Predicate(IfPredicate::new(move |card| {
        card.ip().is_ipv6() || (crate::net::is_virtual(&card.name) && Some(card.ip()) != in_use)
    })))?;
    let host = format!("rw-{}.local.", cfg.device_id);
    // Also publish the IPs in TXT: some phones can't resolve `.local` names.
    let ips = crate::net::phone_ipv4s().iter().map(|ip| ip.to_string()).collect::<Vec<_>>().join(",");
    let proto = protocol::PROTOCOL_VERSION.to_string();
    let props = [
        ("id", cfg.device_id.as_str()),
        ("name", cfg.name.as_str()),
        ("os", std::env::consts::OS),
        ("proto", proto.as_str()),
        ("ips", ips.as_str()),
    ];
    let info = ServiceInfo::new(protocol::MDNS_SERVICE, &cfg.name, &host, "", cfg.port, &props[..])?
        .enable_addr_auto();
    daemon.register(info)?;
    Ok(daemon)
}

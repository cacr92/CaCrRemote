//! LAN listener policy, from `network/lan/lan_transport.cpp`.
//!
//! Address formatting for the TLS layer and the pre-bind interface check.
//! Socket setup, dual-stack probes and TLS stay platform-side.

use std::net::IpAddr;

use crate::lan_identity::{is_ip_address, ALL_INTERFACES};

pub const MAX_PORT: u32 = 65535;

/// IPv6 text with its zone index; v4-mapped addresses read as IPv4.
pub fn socket_address(address: IpAddr, scope: u32) -> String {
    match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => {
            if let Some(mapped) = address.to_ipv4_mapped() {
                return mapped.to_string();
            }
            match scope {
                0 => address.to_string(),
                scope => format!("{address}%{scope}"),
            }
        }
    }
}

/// The wildcard address is always allowed; otherwise the address must be a
/// literal present on this host.
pub fn validate_listener(
    address: &str,
    port: u32,
    interfaces: &[String],
) -> Result<(), &'static str> {
    if port > MAX_PORT {
        return Err("Invalid LAN port");
    }
    if address == ALL_INTERFACES {
        return Ok(());
    }
    if !is_ip_address(address) || !interfaces.iter().any(|found| found == address) {
        return Err("Selected LAN interface is unavailable");
    }
    Ok(())
}

/// Message for a bind failure that is not a policy rejection.
pub fn listen_failure(error: &str) -> String {
    format!("Cannot listen on LAN port: {error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn socket_address_drops_v4_mapping_and_keeps_scope() {
        assert_eq!(
            socket_address(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 0),
            "192.0.2.1"
        );
        let mapped = Ipv4Addr::new(198, 51, 100, 9).to_ipv6_mapped();
        assert_eq!(socket_address(IpAddr::V6(mapped), 7), "198.51.100.9");
        assert_eq!(socket_address(IpAddr::V6(Ipv6Addr::LOCALHOST), 0), "::1");
        assert_eq!(socket_address(IpAddr::V6(Ipv6Addr::LOCALHOST), 3), "::1%3");
    }

    #[test]
    fn listener_must_be_wildcard_or_a_present_interface() {
        let interfaces = vec!["192.0.2.10".to_string(), "2001:db8::5".to_string()];
        assert_eq!(validate_listener(ALL_INTERFACES, 52888, &[]), Ok(()));
        assert_eq!(validate_listener("192.0.2.10", 52888, &interfaces), Ok(()));
        assert_eq!(validate_listener("2001:db8::5", 52888, &interfaces), Ok(()));
        assert_eq!(
            validate_listener("192.0.2.11", 52888, &interfaces),
            Err("Selected LAN interface is unavailable")
        );
        assert_eq!(
            validate_listener("example.com", 52888, &interfaces),
            Err("Selected LAN interface is unavailable")
        );
        assert_eq!(
            validate_listener("192.0.2.10", 65536, &interfaces),
            Err("Invalid LAN port")
        );
        assert_eq!(
            listen_failure("address in use"),
            "Cannot listen on LAN port: address in use"
        );
    }
}

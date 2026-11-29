//! Destination classification for the public-network zone (Phase 16.36/37.1).
//!
//! A resolved address is the only trustworthy statement about where a request
//! would physically go, so the transport validates the **addresses**, not the
//! spelling of the host name. The classes below follow the IANA special-purpose
//! address registries; the zone mapping decides which classes a grant may reach.
//!
//! Two rules make the module worth its size:
//!
//! * **Unknown is refused.** A class that maps to no zone cannot be reached by any
//!   grant, so a newly assigned special range fails closed instead of becoming
//!   reachable by accident.
//! * **Every address counts.** A name that resolves to one public and one private
//!   address is refused as a whole; picking the "good" address would let a
//!   hostile resolver choose the private one.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

/// The network zone an address belongs to (Phase 16.36).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Zone {
    /// This device (`127.0.0.0/8`, `::1`).
    Loopback,
    /// The local network: private, link-local, unique-local and shared address space.
    Local,
    /// The public Internet.
    Public,
}

impl Zone {
    /// Stable key for audit records, settings and diagnostics.
    pub fn key(self) -> &'static str {
        match self {
            Zone::Loopback => "zone.loopback",
            Zone::Local => "zone.local",
            Zone::Public => "zone.public",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Zone::Loopback => "this device",
            Zone::Local => "the local network",
            Zone::Public => "the public Internet",
        }
    }
}

/// What kind of address this is, following the IANA special-purpose registries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AddressClass {
    /// `127.0.0.0/8`, `::1`.
    Loopback,
    /// RFC 1918 space and IPv6 site-local space.
    Private,
    /// `169.254.0.0/16`, `fe80::/10`.
    LinkLocal,
    /// `fc00::/7` and the deprecated `fec0::/10`.
    UniqueLocal,
    /// `100.64.0.0/10` carrier-grade NAT space.
    SharedAddress,
    /// `192.0.2.0/24`, `198.51.100.0/24`, `203.0.113.0/24`, `2001:db8::/32`, `3fff::/20`.
    Documentation,
    /// `198.18.0.0/15`, `2001:2::/48`.
    Benchmark,
    /// Multicast ranges.
    Multicast,
    /// `255.255.255.255`.
    Broadcast,
    /// `0.0.0.0/8`, `::`.
    Unspecified,
    /// Ranges reserved for future or internal use.
    Reserved,
    /// Ranges assigned to a specific protocol, not for general destinations.
    ProtocolAssignment,
    /// Ordinary globally routable space.
    Public,
}

impl AddressClass {
    /// The zone this class belongs to, if a request may reach it at all.
    pub fn zone(self) -> Option<Zone> {
        Some(match self {
            AddressClass::Loopback => Zone::Loopback,
            AddressClass::Private
            | AddressClass::LinkLocal
            | AddressClass::UniqueLocal
            | AddressClass::SharedAddress => Zone::Local,
            AddressClass::Public => Zone::Public,
            // Documentation, benchmark, multicast, broadcast, unspecified,
            // reserved and protocol-assignment space has no legitimate role as
            // an HTTP destination; it stays unreachable rather than being
            // lumped into the public zone.
            AddressClass::Documentation
            | AddressClass::Benchmark
            | AddressClass::Multicast
            | AddressClass::Broadcast
            | AddressClass::Unspecified
            | AddressClass::Reserved
            | AddressClass::ProtocolAssignment => return None,
        })
    }

    /// True when this class maps to a zone.
    pub fn is_routable(self) -> bool {
        self.zone().is_some()
    }

    /// Stable key for audit records and diagnostics.
    pub fn key(self) -> &'static str {
        match self {
            AddressClass::Loopback => "address.loopback",
            AddressClass::Private => "address.private",
            AddressClass::LinkLocal => "address.link_local",
            AddressClass::UniqueLocal => "address.unique_local",
            AddressClass::SharedAddress => "address.shared",
            AddressClass::Documentation => "address.documentation",
            AddressClass::Benchmark => "address.benchmark",
            AddressClass::Multicast => "address.multicast",
            AddressClass::Broadcast => "address.broadcast",
            AddressClass::Unspecified => "address.unspecified",
            AddressClass::Reserved => "address.reserved",
            AddressClass::ProtocolAssignment => "address.protocol",
            AddressClass::Public => "address.public",
        }
    }
}

/// Classify one address. IPv4-mapped and NAT64 addresses are classified by the
/// IPv4 address they carry, so `::ffff:127.0.0.1` is loopback and not "public".
pub fn classify(address: IpAddr) -> AddressClass {
    match address.to_canonical() {
        IpAddr::V4(address) => classify_v4(address),
        IpAddr::V6(address) => classify_v6(address),
    }
}

fn classify_v4(address: Ipv4Addr) -> AddressClass {
    let [a, b, c, d] = address.octets();
    match (a, b, c, d) {
        (0, _, _, _) => AddressClass::Unspecified,
        (10, _, _, _) => AddressClass::Private,
        (100, 64..=127, _, _) => AddressClass::SharedAddress,
        (127, _, _, _) => AddressClass::Loopback,
        (169, 254, _, _) => AddressClass::LinkLocal,
        (172, 16..=31, _, _) => AddressClass::Private,
        (192, 0, 0, _) => AddressClass::ProtocolAssignment,
        (192, 0, 2, _) => AddressClass::Documentation,
        (192, 88, 99, _) => AddressClass::ProtocolAssignment,
        (192, 168, _, _) => AddressClass::Private,
        (198, 18..=19, _, _) => AddressClass::Benchmark,
        (198, 51, 100, _) => AddressClass::Documentation,
        (203, 0, 113, _) => AddressClass::Documentation,
        (255, 255, 255, 255) => AddressClass::Broadcast,
        (224..=239, _, _, _) => AddressClass::Multicast,
        (240..=255, _, _, _) => AddressClass::Reserved,
        _ => AddressClass::Public,
    }
}

fn classify_v6(address: Ipv6Addr) -> AddressClass {
    if address.is_unspecified() {
        return AddressClass::Unspecified;
    }
    if address.is_loopback() {
        return AddressClass::Loopback;
    }
    let segments = address.segments();
    // IPv4-mapped (::ffff:0:0/96) and the deprecated IPv4-compatible form share
    // the same idea: the meaningful destination is the embedded IPv4 address.
    if let Some(v4) = map_ipv4(&segments) {
        return classify_v4(v4);
    }
    match segments[0] {
        0x0064 if segments[1] == 0xff9b && segments[2..6].iter().all(|part| *part == 0) => {
            // 64:ff9b::/96 well-known NAT64 prefix.
            classify_v4(Ipv4Addr::new(
                (segments[6] >> 8) as u8,
                segments[6] as u8,
                (segments[7] >> 8) as u8,
                segments[7] as u8,
            ))
        }
        0x0064 if segments[1] == 0xff9b => AddressClass::Reserved,
        0x0100 if segments[1..4].iter().all(|part| *part == 0) => AddressClass::Reserved,
        0x2001 if segments[1] == 0x0db8 => AddressClass::Documentation,
        0x2001 if segments[1] == 0x0002 => AddressClass::Benchmark,
        0x2001 if segments[1] <= 0x01ff => AddressClass::ProtocolAssignment,
        0x2002 => AddressClass::ProtocolAssignment,
        0x2620 if segments[1] == 0x004f && segments[2] == 0x8000 => {
            AddressClass::ProtocolAssignment
        }
        0x3fff if segments[1] <= 0x0fff => AddressClass::Documentation,
        0x5f00 => AddressClass::Reserved,
        0xfc00..=0xfdff => AddressClass::UniqueLocal,
        0xfe80..=0xfebf => AddressClass::LinkLocal,
        0xfec0..=0xfeff => AddressClass::UniqueLocal,
        0xff00..=0xffff => AddressClass::Multicast,
        _ => AddressClass::Public,
    }
}

/// The IPv4 address carried by an IPv4-mapped or IPv4-compatible address.
fn map_ipv4(segments: &[u16; 8]) -> Option<Ipv4Addr> {
    if !segments[..5].iter().all(|part| *part == 0) || (segments[5] != 0xffff && segments[5] != 0) {
        return None;
    }
    let embedded = Ipv4Addr::new(
        (segments[6] >> 8) as u8,
        segments[6] as u8,
        (segments[7] >> 8) as u8,
        segments[7] as u8,
    );
    // `::` and `::1` are the unspecified and loopback addresses, not an embedded
    // IPv4 destination; both are classified before this point.
    if segments[5] == 0 && (embedded.is_unspecified() || embedded == Ipv4Addr::new(0, 0, 0, 1)) {
        return None;
    }
    Some(embedded)
}

/// The zone of a resolved address, or `None` when no grant may reach it.
pub fn zone_of(address: IpAddr) -> Option<Zone> {
    classify(address).zone()
}

/// Why a set of resolved addresses was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddressRefusal {
    /// The resolver returned nothing.
    Empty,
    /// At least one address belongs to no reachable zone.
    Unroutable {
        address: IpAddr,
        class: AddressClass,
    },
    /// At least one address is outside the zones the grant permits.
    OutsideZones {
        address: IpAddr,
        class: AddressClass,
        zone: Zone,
    },
}

impl AddressRefusal {
    pub fn code(&self) -> &'static str {
        match self {
            AddressRefusal::Empty => "egress.deny.no_address",
            AddressRefusal::Unroutable { .. } => "egress.deny.unroutable",
            AddressRefusal::OutsideZones { .. } => "egress.deny.zone",
        }
    }
}

impl std::fmt::Display for AddressRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AddressRefusal::Empty => f.write_str("the name resolved to no address"),
            AddressRefusal::Unroutable { address, class } => write!(
                f,
                "{} is {} space and is never a valid destination",
                address,
                class.key()
            ),
            AddressRefusal::OutsideZones {
                address,
                class,
                zone,
            } => write!(
                f,
                "{} is {} space ({}), which this approval does not cover",
                address,
                class.key(),
                zone.description()
            ),
        }
    }
}

/// Validate every resolved address, failing closed on the first problem.
pub fn validate_addresses(
    addresses: &[SocketAddr],
    zones: &std::collections::BTreeSet<Zone>,
) -> Result<(), AddressRefusal> {
    if addresses.is_empty() {
        return Err(AddressRefusal::Empty);
    }
    for address in addresses {
        let class = classify(address.ip());
        match class.zone() {
            None => {
                return Err(AddressRefusal::Unroutable {
                    address: address.ip(),
                    class,
                });
            }
            Some(zone) if !zones.contains(&zone) => {
                return Err(AddressRefusal::OutsideZones {
                    address: address.ip(),
                    class,
                    zone,
                });
            }
            Some(_) => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn ipv4_ranges_are_classified_by_the_registry() {
        for (text, class) in [
            ("127.0.0.1", AddressClass::Loopback),
            ("127.255.255.254", AddressClass::Loopback),
            ("10.1.2.3", AddressClass::Private),
            ("172.16.0.1", AddressClass::Private),
            ("172.31.255.255", AddressClass::Private),
            ("172.32.0.1", AddressClass::Public),
            ("192.168.1.1", AddressClass::Private),
            ("169.254.169.254", AddressClass::LinkLocal),
            ("100.64.0.1", AddressClass::SharedAddress),
            ("100.128.0.1", AddressClass::Public),
            ("192.0.2.5", AddressClass::Documentation),
            ("198.51.100.5", AddressClass::Documentation),
            ("203.0.113.5", AddressClass::Documentation),
            ("198.18.0.1", AddressClass::Benchmark),
            ("198.19.255.255", AddressClass::Benchmark),
            ("192.0.0.9", AddressClass::ProtocolAssignment),
            ("192.88.99.1", AddressClass::ProtocolAssignment),
            ("224.0.0.1", AddressClass::Multicast),
            ("255.255.255.255", AddressClass::Broadcast),
            ("0.0.0.0", AddressClass::Unspecified),
            ("240.0.0.1", AddressClass::Reserved),
            ("1.1.1.1", AddressClass::Public),
            ("93.184.216.34", AddressClass::Public),
        ] {
            assert_eq!(classify(ip(text)), class, "{text}");
        }
    }

    #[test]
    fn ipv6_ranges_are_classified_and_embedded_v4_is_not_a_shortcut() {
        for (text, class) in [
            ("::1", AddressClass::Loopback),
            ("::", AddressClass::Unspecified),
            ("fe80::1", AddressClass::LinkLocal),
            ("fc00::1", AddressClass::UniqueLocal),
            ("fd12:3456::1", AddressClass::UniqueLocal),
            ("fec0::1", AddressClass::UniqueLocal),
            ("ff02::1", AddressClass::Multicast),
            ("2001:db8::1", AddressClass::Documentation),
            ("2001:2::1", AddressClass::Benchmark),
            ("2001:0:0:0:0:0:0:1", AddressClass::ProtocolAssignment),
            ("2002::1", AddressClass::ProtocolAssignment),
            ("3fff::1", AddressClass::Documentation),
            ("5f00::1", AddressClass::Reserved),
            // The well-known NAT64 prefix is classified by the IPv4 it carries;
            // mapping to 0.0.0.1 (unspecified space) is not a valid destination.
            ("64:ff9b::1", AddressClass::Unspecified),
            ("64:ff9b::102:304", AddressClass::Public),
            ("2606:4700::1111", AddressClass::Public),
            // An address that merely *contains* a private v4 inside a mapped
            // prefix is private; the engine must not treat it as public.
            ("::ffff:127.0.0.1", AddressClass::Loopback),
            ("::ffff:192.168.0.1", AddressClass::Private),
            ("::ffff:169.254.169.254", AddressClass::LinkLocal),
        ] {
            assert_eq!(classify(ip(text)), class, "{text}");
        }
    }

    #[test]
    fn zones_map_only_for_reachable_classes() {
        assert_eq!(zone_of(ip("127.0.0.1")), Some(Zone::Loopback));
        assert_eq!(zone_of(ip("10.0.0.1")), Some(Zone::Local));
        assert_eq!(zone_of(ip("1.1.1.1")), Some(Zone::Public));
        assert_eq!(zone_of(ip("224.0.0.1")), None);
        assert_eq!(zone_of(ip("192.0.2.1")), None);
        assert_eq!(zone_of(ip("0.0.0.0")), None);
        assert!(!AddressClass::Documentation.is_routable());
        assert!(AddressClass::UniqueLocal.is_routable());
    }

    #[test]
    fn validate_refuses_a_mixed_answer_as_a_whole() {
        let public_only = BTreeSet::from([Zone::Public]);
        let addresses: Vec<SocketAddr> = vec![
            (ip("93.184.216.34"), 80).into(),
            (ip("127.0.0.1"), 80).into(),
        ];
        assert_eq!(
            validate_addresses(&addresses, &public_only),
            Err(AddressRefusal::OutsideZones {
                address: ip("127.0.0.1"),
                class: AddressClass::Loopback,
                zone: Zone::Loopback,
            })
        );
        assert_eq!(
            validate_addresses(&[], &public_only),
            Err(AddressRefusal::Empty)
        );
        let unroutable: Vec<SocketAddr> = vec![(ip("192.0.2.7"), 80).into()];
        assert!(matches!(
            validate_addresses(&unroutable, &public_only),
            Err(AddressRefusal::Unroutable { .. })
        ));
        // The same answer is fine for a grant that covers both zones.
        let both = BTreeSet::from([Zone::Public, Zone::Loopback]);
        assert!(validate_addresses(&addresses, &both).is_ok());
    }

    #[test]
    fn refusal_codes_and_messages_are_machine_readable() {
        assert_eq!(AddressRefusal::Empty.code(), "egress.deny.no_address");
        let refusal = AddressRefusal::OutsideZones {
            address: ip("10.0.0.1"),
            class: AddressClass::Private,
            zone: Zone::Local,
        };
        assert_eq!(refusal.code(), "egress.deny.zone");
        assert!(refusal.to_string().contains("local network"), "{refusal}");
        assert_eq!(
            AddressRefusal::Unroutable {
                address: ip("224.0.0.1"),
                class: AddressClass::Multicast
            }
            .code(),
            "egress.deny.unroutable"
        );
    }
}

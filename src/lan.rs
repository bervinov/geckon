//! The local network: which address the Mac has and who is its neighbor there. ports.rs opens the ports for it,
//! and net.rs accepts the connections.

use std::{
    ffi::CStr,
    mem::zeroed,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket},
};

/// One of the addresses of the Mac.
struct Own {
    /// A cable or Wi-Fi, not a VPN and not a bridge to virtual machines.
    real: bool,
    /// A VPN: at the other end is one peer, not a network.
    tunnel: bool,
    address: IpAddr,
    mask: IpAddr,
}

/// The address of the Mac in the local network: of the interface that the usual route takes. None: there is no network.
pub fn address() -> Option<IpAddr> {
    // connect on UDP sends nothing, it only chooses a route. 192.0.2.1 belongs to nobody (RFC 5737).
    let route = |socket: UdpSocket| socket.connect(("192.0.2.1", 9)).and_then(|()| socket.local_addr());
    let usual = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(route).ok().map(|address| address.ip());
    let own = own();
    let direct = own.iter().find(|own| !own.tunnel && Some(own.address) == usual);
    // The route may go through a VPN, and the neighbors know the Mac by its address in the network itself.
    let real = |own: &&Own| own.real && matches!(own.address, IpAddr::V4(ip) if !ip.is_link_local());
    direct.or_else(|| own.iter().find(real)).map(|own| own.address)
}

/// Is it a neighbor in the local network? By IPv6, and sometimes by IPv4, the Mac can be seen right from the internet.
pub fn near(peer: IpAddr) -> bool {
    match peer.to_canonical() {
        // 100.64.0.0/10 is what providers and Tailscale give out inside their networks (RFC 6598).
        IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() || matches!(ip.octets(), [100, 64..=127, ..]) => true,
        IpAddr::V6(ip) if ip.is_unique_local() || ip.is_unicast_link_local() => true,
        ip => ip.is_loopback() || own().iter().any(|own| !own.tunnel && together(ip, own.address, own.mask)),
    }
}

fn together(one: IpAddr, other: IpAddr, mask: IpAddr) -> bool {
    match (one, other, mask) {
        (IpAddr::V4(one), IpAddr::V4(other), IpAddr::V4(mask)) => one & mask == other & mask,
        (IpAddr::V6(one), IpAddr::V6(other), IpAddr::V6(mask)) => one & mask == other & mask,
        _ => false,
    }
}

fn own() -> Vec<Own> {
    let mut list = Vec::new();
    // SAFETY: the list from getifaddrs lives until freeifaddrs at the end, and we walk it only until then.
    unsafe {
        let mut first = std::ptr::null_mut();
        if libc::getifaddrs(&mut first) != 0 {
            return list;
        }
        let mut next = first.cast_const();
        while let Some(one) = next.as_ref() {
            next = one.ifa_next;
            let Some(family) = one.ifa_addr.as_ref().map(|address| address.sa_family.into()) else { continue };
            if let (Some(address), Some(mask)) = (read(one.ifa_addr, family), read(one.ifa_netmask, family)) {
                let flag = |flag: i32| one.ifa_flags & flag as u32 != 0;
                let real = CStr::from_ptr(one.ifa_name).to_bytes().starts_with(b"en") && flag(libc::IFF_RUNNING);
                list.push(Own { real, tunnel: flag(libc::IFF_POINTOPOINT), address, mask });
            }
        }
        libc::freeifaddrs(first);
    }
    list
}

/// An address or a mask. macOS does not keep the zeros at the end of a mask, and its family may be missing.
unsafe fn read(place: *const libc::sockaddr, family: i32) -> Option<IpAddr> {
    // SAFETY: we copy as much as the address has, but no more than `whole` holds, and it is no shorter than any address.
    unsafe {
        let mut whole: libc::sockaddr_storage = zeroed();
        let length = usize::from(place.as_ref()?.sa_len).min(size_of_val(&whole));
        std::ptr::copy_nonoverlapping(place.cast::<u8>(), (&raw mut whole).cast(), length);
        match family {
            libc::AF_INET => {
                Some(Ipv4Addr::from_bits(u32::from_be((*(&raw const whole).cast::<libc::sockaddr_in>()).sin_addr.s_addr)).into())
            }
            libc::AF_INET6 => Some(Ipv6Addr::from((*(&raw const whole).cast::<libc::sockaddr_in6>()).sin6_addr.s6_addr).into()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbours() {
        let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
        for peer in [
            "127.0.0.1", "::1", "::ffff:127.0.0.1", "192.168.1.5", "::ffff:192.168.1.5", "10.1.2.3", "172.20.10.2", "169.254.3.4",
            "100.100.1.1", "fe80::1", "fd12::1",
        ] {
            assert!(near(ip(peer)), "{peer} is a neighbor");
        }
        for peer in ["8.8.8.8", "::ffff:8.8.8.8", "172.32.0.1", "100.128.0.1", "2001:db8::1", "2606:4700::1111"] {
            assert!(!near(ip(peer)), "{peer} is from the internet");
        }
        // The Mac's own address in the network: the Mac sees itself under it.
        assert!(address().is_none_or(near));
    }

    #[test]
    fn networks() {
        let same = |one: &str, other: &str, mask: &str| together(one.parse().unwrap(), other.parse().unwrap(), mask.parse().unwrap());
        assert!(same("203.0.113.7", "203.0.113.200", "255.255.255.0"));
        assert!(!same("203.0.114.7", "203.0.113.200", "255.255.255.0"));
        assert!(same("2001:db8:1:2::7", "2001:db8:1:2:aaaa::1", "ffff:ffff:ffff:ffff::"));
        assert!(!same("2001:db8:1:3::7", "2001:db8:1:2:aaaa::1", "ffff:ffff:ffff:ffff::"));
        assert!(!same("203.0.113.7", "2001:db8::1", "::"));
        // 127.0.0.1 has the mask 255.0.0.0: this shows that it has been read correctly.
        let own = own();
        let home = own.iter().find(|own| own.address == IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
        assert_eq!((home.mask, home.real, home.tunnel), (IpAddr::V4(Ipv4Addr::new(255, 0, 0, 0)), false, false));
        let home = own.iter().find(|own| own.address == IpAddr::V6(Ipv6Addr::LOCALHOST)).unwrap();
        assert_eq!(home.mask, IpAddr::V6(Ipv6Addr::from_bits(u128::MAX)));
    }
}

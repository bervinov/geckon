//! Addresses with a meaning of their own. On the Mac the network of the virtual machine has them (see src/net.rs).

use std::net::Ipv4Addr;

/// Containers with the host network answer here.
pub const GUEST: Ipv4Addr = Ipv4Addr::LOCALHOST;
/// The Mac comes to containers from an address of its own. Nobody has this one.
pub const GATEWAY: Ipv4Addr = Ipv4Addr::UNSPECIFIED;

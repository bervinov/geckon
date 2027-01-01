//! Ethernet frames, and IP and TCP in them: parsing, building, checksums.

use super::*;

pub const GUEST_MAC: [u8; 6] = [0x5a, 0x94, 0xef, 0xe4, 0x0c, 0xee];
pub(super) const OWN_MAC: [u8; 6] = [0x5a, 0x94, 0xef, 0xe4, 0x0c, 0xdd];

pub(super) const VNET: usize = 12;
pub(super) const ETHERNET: usize = 14;
pub(super) const IP: usize = VNET + ETHERNET;
pub(super) const FIN: u8 = 1;
pub(super) const SYN: u8 = 2;
pub(super) const RST: u8 = 4;
pub(super) const PSH: u8 = 8;
pub(super) const ACK: u8 = 16;

pub(super) fn ethernet(kind: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(IP + 60);
    head.resize(VNET, 0);
    head.extend(GUEST_MAC);
    head.extend(OWN_MAC);
    head.extend(kind.to_be_bytes());
    head
}

/// The checksum is left to Linux: it finishes it only if somebody needs it. `place` is where it is after the IP header.
pub(super) fn sum_later(head: &mut [u8], place: u16) {
    head[0] = 1;
    head[6..8].copy_from_slice(&((ETHERNET + 20) as u16).to_le_bytes());
    head[8..10].copy_from_slice(&place.to_le_bytes());
}

/// Whether a packet joined from pieces is intact. Each container numbers its packets in its own
/// way, but they all share one address, so pieces of different packets may meet under one number.
pub(super) fn intact(from: Ipv4Addr, to: Ipv4Addr, protocol: u8, packet: &[u8]) -> bool {
    let addresses = match protocol {
        17 if packet.get(6..8) == Some(&[0, 0]) => return true, // the program chose to send no checksum
        17 => checksum(17 + packet.len() as u32, &[from.octets(), to.octets()].concat()),
        _ => 0,
    };
    checksum(addresses as u32, packet) == 0xffff
}

pub(super) fn ip_header(from: Ipv4Addr, to: Ipv4Addr, protocol: u8, length: usize, number: u16) -> [u8; 20] {
    let mut head = [0; 20];
    (head[0], head[8], head[9]) = (0x45, 64, protocol);
    head[2..4].copy_from_slice(&(20 + length as u16).to_be_bytes());
    head[4..6].copy_from_slice(&number.to_be_bytes());
    if protocol == 6 {
        head[6] = 0x40; // do not fragment
    }
    head[12..16].copy_from_slice(&from.octets());
    head[16..20].copy_from_slice(&to.octets());
    let sum = !checksum(0, &head);
    head[10..12].copy_from_slice(&sum.to_be_bytes());
    head
}

#[allow(clippy::too_many_arguments)]
pub(super) fn tcp_header(flow: &Flow, mss: usize, seq: u32, ack: u32, flags: u8, window: u16, options: &[u8], length: usize) -> Vec<u8> {
    let size = 20 + options.len();
    let mut head = ethernet(0x0800);
    // And so is cutting it into packets.
    sum_later(&mut head, 16);
    if length > mss {
        head[1] = 1;
        head[4..6].copy_from_slice(&(mss as u16).to_le_bytes());
    }
    head[2..4].copy_from_slice(&((ETHERNET + 20 + size) as u16).to_le_bytes());
    head.extend(ip_header(*flow.1.ip(), *flow.0.ip(), 6, size + length, 0));
    head.extend(flow.1.port().to_be_bytes());
    head.extend(flow.0.port().to_be_bytes());
    head.extend(seq.to_be_bytes());
    head.extend(ack.to_be_bytes());
    head.extend([(size as u8 / 4) << 4, flags]);
    head.extend(window.to_be_bytes());
    let addresses = checksum(6 + (size + length) as u32, &head[IP + 12..IP + 20]);
    head.extend(addresses.to_be_bytes());
    head.extend([0, 0]);
    head.extend(options);
    head
}

/// Puts a frame into the memory of Linux. false: there is no room.
pub(super) fn emit(wire: &mut Wire, places: &mut Vec<(u16, iovec)>, head: &[u8], body: [&[u8]; 2]) -> bool {
    if !wire.reserve(head.len() + body[0].len() + body[1].len(), places) {
        return false;
    }
    let buffers = fill(places, head, body);
    wire.send(&buffers);
    true
}

/// Copies a frame into the place taken for it. Returns how much went into each buffer: with this it is given to Linux (Wire::send).
pub(super) fn fill(places: &[(u16, iovec)], head: &[u8], body: [&[u8]; 2]) -> Vec<(u16, u32)> {
    let mut left = head.len() + body[0].len() + body[1].len();
    let mut sources = [head, body[0], body[1]].into_iter();
    let mut source: &[u8] = &[];
    let mut buffers: Vec<(u16, u32)> = Vec::with_capacity(places.len());
    for &(id, part) in places {
        if buffers.last().is_none_or(|&(last, _)| last != id) {
            buffers.push((id, 0));
        }
        let mut offset = 0;
        while offset < part.iov_len && left > 0 {
            while source.is_empty() {
                source = sources.next().unwrap_or(&[]);
            }
            let count = source.len().min(part.iov_len - offset);
            // SAFETY: the place is inside a buffer that Linux gave us (Wire::reserve), it
            // is ours until Wire::send. `count` is no more than what is left on both sides.
            unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), part.iov_base.cast::<u8>().add(offset), count) };
            source = &source[count..];
            (offset, left) = (offset + count, left - count);
        }
        buffers.last_mut().unwrap().1 += offset as u32;
    }
    let first = places[0].1;
    if first.iov_len < VNET {
        // The real driver never gives such buffers. We return them empty, and the frame is lost.
        buffers.iter_mut().for_each(|(_, size)| *size = 0);
    } else {
        // SAFETY: the first piece has VNET bytes or more, this number is their last. Byte arrays need no alignment.
        let count = unsafe { first.iov_base.cast::<u8>().add(10).cast::<[u8; 2]>() };
        // SAFETY: the same.
        unsafe { count.write((buffers.len() as u16).to_le_bytes()) };
    }
    buffers
}

pub(super) fn checksum(start: u32, data: &[u8]) -> u16 {
    let mut sum = start as u64;
    for pair in data.chunks(2) {
        sum += u16::from_be_bytes([pair[0], *pair.get(1).unwrap_or(&0)]) as u64;
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    sum as u16
}

/// macOS gives ping answers to all who wait for them, and containers in different VMs send pings with one and the same
/// number. So on the Mac every VM has numbers of its own. The second call brings the former number back.
pub(super) fn own_number(ping: &mut [u8]) {
    let own = (std::process::id() as u16).to_be_bytes();
    ping[4] ^= own[0];
    ping[5] ^= own[1];
}

pub(super) fn be16(data: &[u8]) -> u16 {
    u16::from_be_bytes([data[0], data[1]])
}

pub(super) fn be32(data: &[u8]) -> u32 {
    u32::from_be_bytes([data[0], data[1], data[2], data[3]])
}

pub(super) fn address(data: &[u8]) -> Ipv4Addr {
    Ipv4Addr::new(data[0], data[1], data[2], data[3])
}

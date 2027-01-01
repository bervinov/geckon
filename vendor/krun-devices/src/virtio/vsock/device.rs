// Changed for geckon, see vendor/krun-devices.patch.
// Copyright 2018 Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Portions Copyright 2017 The Chromium OS Authors. All rights reserved.
// Use of this source code is governed by a BSD-style license that can be
// found in the THIRD-PARTY file.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use utils::byte_order;
use utils::eventfd::EventFd;
use vm_memory::GuestMemoryMmap;

use super::super::{
    ActivateError, ActivateResult, DeviceQueue, DeviceState, Queue as VirtQueue, QueueConfig,
    VirtioDevice,
};
use super::TsiFlags;
use super::muxer::VsockMuxer;
use super::packet::VsockPacket;
use super::{defs, defs::uapi};
use crate::virtio::InterruptTransport;

pub(crate) const RXQ_INDEX: usize = 0;
pub(crate) const TXQ_INDEX: usize = 1;
pub(crate) const EVQ_INDEX: usize = 2;

/// The virtio features supported by our vsock device:
/// - VIRTIO_F_VERSION_1: the device conforms to at least version 1.0 of the VirtIO spec.
/// - VIRTIO_F_IN_ORDER: the device returns used buffers in the same order that the driver makes
///   them available.
pub(crate) const AVAIL_FEATURES: u64 = (1 << uapi::VIRTIO_F_VERSION_1 as u64)
    | (1 << uapi::VIRTIO_F_IN_ORDER as u64)
    | (1 << uapi::VIRTIO_VSOCK_F_DGRAM);

pub struct Vsock {
    cid: u64,
    pub(crate) muxer: VsockMuxer,
    pub(crate) queue_rx: Option<Arc<Mutex<VirtQueue>>>,
    pub(crate) queue_tx: Option<Arc<Mutex<VirtQueue>>>,
    // Queue events are stored separately for event handling.
    pub(crate) queue_events: Vec<Arc<EventFd>>,
    pub(crate) avail_features: u64,
    pub(crate) acked_features: u64,
    pub(crate) activate_evt: EventFd,
    pub(crate) device_state: DeviceState,
}

impl Vsock {
    /// Create a new virtio-vsock device with the given VM CID.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cid: u64,
        host_port_map: Option<HashMap<u16, u16>>,
        unix_ipc_port_map: Option<HashMap<u32, (PathBuf, bool)>>,
        tsi_flags: TsiFlags,
        proxy_limit: Option<usize>,
        send_queue_budget: Option<usize>,
    ) -> super::Result<Vsock> {
        Ok(Vsock {
            cid,
            muxer: VsockMuxer::new(
                cid,
                host_port_map,
                unix_ipc_port_map,
                tsi_flags,
                proxy_limit,
                send_queue_budget,
            )?,
            queue_rx: None,
            queue_tx: None,
            queue_events: Vec::new(),
            avail_features: AVAIL_FEATURES,
            acked_features: 0,
            activate_evt: EventFd::new(utils::eventfd::EFD_NONBLOCK)
                .map_err(super::VsockError::EventFd)?,
            device_state: DeviceState::Inactive,
        })
    }

    pub fn id(&self) -> &str {
        defs::VSOCK_DEV_ID
    }

    pub fn cid(&self) -> u64 {
        self.cid
    }

    /// Walk the driver-provided RX queue buffers and attempt to fill them up with any data that we
    /// have pending. Return `true` if descriptors have been added to the used ring, and `false`
    /// otherwise.
    pub fn process_stream_rx(&mut self) -> bool {
        debug!("process_stream_rx()");
        let mem = match self.device_state {
            DeviceState::Activated(ref mem, _) => mem,
            // This should never happen, it's been already validated in the event handler.
            DeviceState::Inactive => unreachable!(),
        };

        let mut have_used = false;

        debug!("process_rx before while");
        let queue_rx = self
            .queue_rx
            .as_ref()
            .expect("queue_rx should exist when activated");
        let mut queue_rx = queue_rx.lock().unwrap();
        while let Some(head) = queue_rx.pop(mem) {
            debug!("process_rx inside while");
            let used_len = match VsockPacket::from_rx_virtq_head(&head) {
                Ok(mut pkt) => {
                    if self.muxer.recv_pkt(&mut pkt).is_ok() {
                        pkt.finish_rx().unwrap_or(0)
                    } else {
                        // We are using a consuming iterator over the virtio buffers, so, if we can't
                        // fill in this buffer, we'll need to undo the last iterator step.
                        queue_rx.undo_pop();
                        break;
                    }
                }
                Err(e) => {
                    warn!("RX queue error: {e:?}");
                    0
                }
            };

            debug!("process_rx: something to queue");
            have_used = true;
            if let Err(e) = queue_rx.add_used(mem, head.index, used_len) {
                error!("failed to add used elements to the queue: {e:?}");
            }
        }

        have_used
    }

    /// Walk the driver-provided TX queue buffers, package them up as vsock packets, and process
    /// them. Return `true` if descriptors have been added to the used ring, and `false` otherwise.
    ///
    /// geckon: while we empty the queue, the guest need not report every packet: a report is an exit
    /// from the virtual machine.
    pub fn process_stream_tx(&mut self) -> bool {
        let (mut have_used, mut waiting) = (false, false);
        loop {
            self.set_tx_reports(false);
            let sent = self.empty_stream_tx(None);
            have_used |= sent;
            // A packet that has come just before the reports were on again: nobody will tell about it.
            // One that was waiting already and still cannot be sent is left for the next report.
            if !self.set_tx_reports(true) || (waiting && !sent) {
                return have_used;
            }
            waiting = true;
        }
    }

    /// Returns `true` if packets are waiting.
    fn set_tx_reports(&self, on: bool) -> bool {
        let (DeviceState::Activated(mem, _), Some(queue)) = (&self.device_state, &self.queue_tx)
        else {
            return false;
        };
        let mut queue = queue.lock().unwrap();
        if on {
            queue.enable_notification(mem).unwrap_or(false)
        } else {
            queue.disable_notification(mem).is_err()
        }
    }

    /// geckon: `little` is for so many bytes of short messages. What nobody waits for, or what is long, stays in the queue.
    fn empty_stream_tx(&mut self, mut little: Option<usize>) -> bool {
        debug!("process_stream_tx()");
        let mem = match self.device_state {
            DeviceState::Activated(ref mem, _) => mem,
            // This should never happen, it's been already validated in the event handler.
            DeviceState::Inactive => unreachable!(),
        };

        let mut have_used = false;

        let queue_tx = self
            .queue_tx
            .as_ref()
            .expect("queue_tx should exist when activated");
        let mut queue_tx = queue_tx.lock().unwrap();
        while let Some(head) = queue_tx.pop(mem) {
            if let Some(tell) = super::LEAVING.get() {
                tell();
            }
            if let Some(left) = &mut little {
                let len = VsockPacket::urgent(&head).map_or(usize::MAX, |len| len.max(1024));
                if len > *left {
                    queue_tx.undo_pop();
                    break;
                }
                *left -= len;
            }
            let pkt = match VsockPacket::from_tx_virtq_head(&head) {
                Ok(pkt) => pkt,
                Err(e) => {
                    error!("error reading TX packet: {e:?}");
                    have_used = true;
                    if let Err(e) = queue_tx.add_used(mem, head.index, 0) {
                        error!("failed to add used elements to the queue: {e:?}");
                    }
                    continue;
                }
            };

            if pkt.type_() == uapi::VSOCK_TYPE_DGRAM {
                debug!("process_stream_tx() is DGRAM");
                if self.muxer.send_dgram_pkt(&pkt).is_err() {
                    queue_tx.undo_pop();
                    break;
                }
            } else {
                debug!("process_stream_tx() is STREAM");
                if self.muxer.send_stream_pkt(&pkt).is_err() {
                    queue_tx.undo_pop();
                    break;
                }
            }

            have_used = true;
            if let Err(e) = queue_tx.add_used(mem, head.index, 0) {
                error!("failed to add used elements to the queue: {e:?}");
            }
        }

        have_used
    }
}

impl VirtioDevice for Vsock {
    fn avail_features(&self) -> u64 {
        self.avail_features
    }

    fn acked_features(&self) -> u64 {
        self.acked_features
    }

    fn set_acked_features(&mut self, acked_features: u64) {
        self.acked_features = acked_features
    }

    fn device_type(&self) -> u32 {
        uapi::VIRTIO_ID_VSOCK
    }

    fn device_name(&self) -> &str {
        "vsock"
    }

    fn queue_config(&self) -> &[QueueConfig] {
        &defs::QUEUE_CONFIG
    }

    fn config_len(&self) -> Option<u32> {
        Some(8)
    }

    fn read_config(&self, offset: u64, data: &mut [u8]) {
        match offset {
            0 if data.len() == 8 => byte_order::write_le_u64(data, self.cid()),
            0 if data.len() == 4 => {
                byte_order::write_le_u32(data, (self.cid() & 0xffff_ffff) as u32)
            }
            4 if data.len() == 4 => {
                byte_order::write_le_u32(data, ((self.cid() >> 32) & 0xffff_ffff) as u32)
            }
            _ => warn!(
                "virtio-vsock received invalid read request of {} bytes at offset {}",
                data.len(),
                offset
            ),
        }
    }

    fn write_config(&mut self, offset: u64, data: &[u8]) {
        warn!(
            "guest driver attempted to write device config (offset={:x}, len={:x})",
            offset,
            data.len()
        );
    }

    fn activate(
        &mut self,
        mem: GuestMemoryMmap,
        interrupt: InterruptTransport,
        queues: Vec<DeviceQueue>,
    ) -> ActivateResult {
        if queues.len() != defs::NUM_QUEUES {
            error!(
                "Cannot perform activate. Expected {} queue(s), got {}",
                defs::NUM_QUEUES,
                queues.len()
            );
            return Err(ActivateError::BadActivate);
        }

        if self.activate_evt.write(1).is_err() {
            error!("Cannot write to activate_evt",);
            return Err(ActivateError::BadActivate);
        }

        // Store queue events for event handling.
        self.queue_events = queues.iter().map(|dq| dq.event.clone()).collect();

        // Extract queues from DeviceQueues and wrap in Arc<Mutex<>>.
        let mut queues_vec: Vec<VirtQueue> = queues.into_iter().map(|dq| dq.queue).collect();
        // Note: EVQ (index 2) is currently unused, we just take it to maintain the vec.
        let _evq = queues_vec.pop().unwrap();
        let tx_queue = queues_vec.pop().unwrap();
        let rx_queue = queues_vec.pop().unwrap();

        self.queue_tx = Some(Arc::new(Mutex::new(tx_queue)));
        self.queue_rx = Some(Arc::new(Mutex::new(rx_queue)));
        self.muxer.activate(
            mem.clone(),
            self.queue_rx.clone().unwrap(),
            interrupt.clone(),
        );

        self.device_state = DeviceState::Activated(mem, interrupt);

        Ok(())
    }

    fn is_activated(&self) -> bool {
        self.device_state.is_activated()
    }

    /// geckon: a program that says a few words to the Mac waits for the answer, and it takes longer to wake up our thread
    /// than to pass them on. A stream is better off with the thread: it copies while the program goes on.
    fn at_once(&mut self, index: u32) -> bool {
        if index as usize != TXQ_INDEX || !self.is_activated() {
            return false;
        }
        const LITTLE: usize = 4096;
        let mut used = self.empty_stream_tx(Some(LITTLE));
        if self.muxer.has_pending_rx() {
            used |= self.process_stream_rx();
        }
        if used {
            self.device_state.signal_used_queue();
        }
        let (DeviceState::Activated(mem, _), Some(queue)) = (&self.device_state, &self.queue_tx) else {
            return false;
        };
        queue.lock().unwrap().is_empty(mem)
    }
}

#[cfg(test)]
mod tests {
    use std::hint::spin_loop;
    use std::sync::atomic::{Ordering, fence};
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use vm_memory::{Bytes, GuestAddress};

    use super::*;
    use crate::virtio::device::{InterruptHandler, InterruptType};
    use crate::virtio::queue::{VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE, tests::VirtQueue as TestQueue};

    struct Nobody;

    impl InterruptHandler for Nobody {
        fn try_signal(&self, _: InterruptType) -> Result<(), crate::Error> {
            Ok(())
        }
    }

    fn device(mem: &GuestMemoryMmap, ring: &TestQueue) -> Vsock {
        let mut vsock = Vsock::new(3, None, None, TsiFlags::empty(), None, None).unwrap();
        vsock.queue_tx = Some(Arc::new(Mutex::new(ring.create_queue())));
        let interrupt = InterruptTransport::from_handler(Arc::new(Nobody));
        vsock.device_state = DeviceState::Activated(mem.clone(), interrupt);
        // The device has nothing to read in such a buffer and gives it back at once.
        for i in 0..8 {
            ring.dtable[i].set(0x4000, 64, VIRTQ_DESC_F_WRITE, 0);
            ring.avail.ring[i].set(i as u16);
        }
        vsock
    }

    #[test]
    fn no_packet_is_left_behind() {
        const PACKETS: u16 = 30_000;
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x8000)]).unwrap();
        let ring = TestQueue::new(GuestAddress(0), &mem, 8);
        let mut vsock = device(&mem, &ring);
        let (avail, used) = (ring.avail.idx.location, ring.used.idx.location);
        let (quiet, guest) = (ring.used.flags.location, mem.clone());
        let (report, reports) = mpsc::channel();
        thread::spawn(move || {
            for count in 1..=PACKETS {
                // The next packet may come at any point of the loop that empties the queue.
                for _ in 0..u32::from(count).wrapping_mul(2_654_435_761) >> 25 {
                    spin_loop();
                }
                guest.store(count, avail, Ordering::Release).unwrap();
                fence(Ordering::SeqCst);
                if guest.load::<u16>(quiet, Ordering::Relaxed).unwrap() == 0 {
                    report.send(()).unwrap();
                }
                let begin = Instant::now();
                while guest.load::<u16>(used, Ordering::Acquire).unwrap() != count {
                    if begin.elapsed() > Duration::from_secs(10) {
                        return;
                    }
                    spin_loop();
                }
            }
        });
        for (count, ()) in reports.iter().enumerate() {
            // The second one is about a packet that has been taken already.
            for _ in 0..=count % 2 {
                vsock.process_stream_tx();
            }
        }
        assert_eq!(ring.used.idx.get(), PACKETS);
    }

    #[test]
    fn a_few_words_go_at_once_and_the_rest_waits_for_the_thread() {
        const TX: u32 = TXQ_INDEX as u32;
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x8000)]).unwrap();
        let ring = TestQueue::new(GuestAddress(0), &mem, 16);
        let mut vsock = device(&mem, &ring);
        // Real packets for somebody who does not exist: the device takes them and says nothing.
        let packet = |i: usize, op: u16, len: u32| {
            let header = 0x4000 + i as u64 * 64;
            let next = if len > 0 { VIRTQ_DESC_F_NEXT } else { 0 };
            ring.dtable[i].set(header, 44, next, 8 + i as u16);
            ring.dtable[8 + i].set(0x5000, len.max(1), 0, 0);
            ring.avail.ring[i].set(i as u16);
            mem.write_obj(len, GuestAddress(header + 24)).unwrap();
            mem.write_obj(op, GuestAddress(header + 30)).unwrap();
        };
        let ready = |count: u16| ring.avail.idx.set(count);
        let gone = || (ring.used.idx.get(), ring.used.flags.get());

        packet(0, uapi::VSOCK_OP_RW, 100);
        packet(1, uapi::VSOCK_OP_SHUTDOWN, 0);
        ready(2);
        assert!(vsock.at_once(TX), "nothing is left");
        assert_eq!(gone(), (2, 0), "and the guest still reports");
        assert!(vsock.at_once(TX), "a report about what has gone already");

        packet(2, uapi::VSOCK_OP_RW, 100);
        packet(3, uapi::VSOCK_OP_CREDIT_UPDATE, 0);
        ready(4);
        assert!(!vsock.at_once(TX), "nobody waits for this");
        assert_eq!(gone(), (3, 0));
        assert!(vsock.process_stream_tx());
        assert_eq!(gone(), (4, 0));

        packet(4, uapi::VSOCK_OP_RW, 3000);
        packet(5, uapi::VSOCK_OP_RW, 3000);
        ready(6);
        assert!(!vsock.at_once(TX), "one message is little, a stream is not");
        assert_eq!(gone(), (5, 0));
        assert!(vsock.process_stream_tx());
        packet(6, uapi::VSOCK_OP_RW, 5000);
        ready(7);
        assert!(!vsock.at_once(TX));
        assert_eq!(gone(), (6, 0));
        assert!(vsock.process_stream_tx());
        assert_eq!(gone(), (7, 0));

        assert!(!vsock.at_once(RXQ_INDEX as u32) && !vsock.at_once(7), "other queues are as before");
        vsock.device_state = DeviceState::Inactive;
        assert!(!vsock.at_once(TX));
    }

    #[test]
    fn guest_reports_again_when_tx_is_empty() {
        let mem = GuestMemoryMmap::from_ranges(&[(GuestAddress(0), 0x8000)]).unwrap();
        let ring = TestQueue::new(GuestAddress(0), &mem, 8);
        let mut vsock = device(&mem, &ring);
        ring.avail.idx.set(3);
        assert!(vsock.process_stream_tx());
        assert_eq!((ring.used.idx.get(), ring.used.flags.get()), (3, 0));

        // A number that is not in the ring: no endless wait for it, and the guest still reports.
        ring.avail.ring[3].set(100);
        ring.avail.idx.set(4);
        assert!(!vsock.process_stream_tx());
        assert_eq!((ring.used.idx.get(), ring.used.flags.get()), (3, 0));
    }
}

//! virtio-rng: entropy from arc4random. Processed inline (it is tiny).

use std::io;
use std::sync::Arc;

use super::{ActivateCtx, Queue, VirtioDevice};
use crate::irq::{IrqLine, VIRTIO_INT_USED};
use crate::memory::GuestMemory;

#[derive(Default)]
pub struct Rng {
    active: Option<(Arc<GuestMemory>, Queue, Arc<IrqLine>)>,
}

impl VirtioDevice for Rng {
    fn device_id(&self) -> u32 {
        4
    }
    fn name(&self) -> &'static str {
        "virtio-rng"
    }
    fn features(&self) -> u64 {
        super::BASE_FEATURES
    }
    fn queue_sizes(&self) -> Vec<u16> {
        vec![64]
    }
    fn read_config(&self, _o: u64, d: &mut [u8]) {
        d.fill(0)
    }
    fn activate(&mut self, mut ctx: ActivateCtx) -> io::Result<()> {
        self.active = Some((ctx.mem, ctx.queues.remove(0), ctx.irq));
        Ok(())
    }
    fn notify(&mut self, _q: u16) {
        let Some((mem, q, irq)) = self.active.as_mut() else { return };
        loop {
            while let Some(chain) = q.pop(mem) {
                let mut total = 0u32;
                for d in chain.writable() {
                    if let Some(s) = mem.slice(d.addr, d.len as usize) {
                        unsafe { libc::arc4random_buf(s.as_mut_ptr().cast(), s.len()) };
                        total += d.len;
                    }
                }
                let _ = q.add_used(mem, chain.head, total);
            }
            if !q.enable_notification(mem) {
                break;
            }
        }
        if q.needs_notification(mem) {
            irq.raise(VIRTIO_INT_USED);
        }
    }
    fn reset(&mut self) {
        self.active = None;
    }
}

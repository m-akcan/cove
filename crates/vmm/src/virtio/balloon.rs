//! virtio-balloon used purely for *free page reporting*: the guest tells us
//! which (2 MiB+) blocks of its RAM are free, and we hand them back to macOS
//! immediately. No inflate/deflate guessing games.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{ActivateCtx, Queue, VirtioDevice};
use crate::event::{Kqueue, Waker, empty_event};
use crate::irq::{IrqLine, VIRTIO_INT_USED};
use crate::memory::GuestMemory;

const VIRTIO_BALLOON_F_REPORTING: u64 = 1 << 5;

#[derive(Default)]
pub struct BalloonStats {
    pub reported_bytes: AtomicU64,
    pub reports: AtomicU64,
}

pub struct Balloon {
    stats: Arc<BalloonStats>,
    waker: Option<Waker>,
}

impl Balloon {
    pub fn new() -> (Self, Arc<BalloonStats>) {
        let stats = Arc::new(BalloonStats::default());
        (Self { stats: stats.clone(), waker: None }, stats)
    }
}

impl VirtioDevice for Balloon {
    fn device_id(&self) -> u32 {
        5
    }
    fn name(&self) -> &'static str {
        "virtio-balloon"
    }
    fn features(&self) -> u64 {
        super::BASE_FEATURES | VIRTIO_BALLOON_F_REPORTING
    }
    fn queue_sizes(&self) -> Vec<u16> {
        // inflate, deflate, reporting
        vec![64, 64, 32]
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        super::read_config_bytes(&[0u8; 16], offset, data);
    }
    fn activate(&mut self, ctx: ActivateCtx) -> io::Result<()> {
        if ctx.features & VIRTIO_BALLOON_F_REPORTING == 0 {
            log::warn!("virtio-balloon: guest did not accept free page reporting");
            return Ok(());
        }
        let kq = Kqueue::new()?;
        let waker = Waker::new(kq.clone(), 1)?;
        let mut queues = ctx.queues;
        let mut rq: Queue = queues.pop().unwrap();
        let mem: Arc<GuestMemory> = ctx.mem;
        let irq: Arc<IrqLine> = ctx.irq;
        let stats = self.stats.clone();
        std::thread::Builder::new().name("balloon".into()).spawn(move || {
            let mut evs = [empty_event(); 4];
            loop {
                let gate = mem.enter();
                let mut used = false;
                loop {
                    while let Some(chain) = rq.pop(&mem) {
                        for d in chain.descs.iter() {
                            match mem.discard(d.addr, d.len as u64) {
                                Ok(n) => {
                                    stats.reported_bytes.fetch_add(n, Ordering::Relaxed);
                                }
                                Err(e) => log::warn!("balloon: discard {:#x}+{:#x}: {e}", d.addr, d.len),
                            }
                        }
                        stats.reports.fetch_add(1, Ordering::Relaxed);
                        let _ = rq.add_used(&mem, chain.head, 0);
                        used = true;
                    }
                    if !rq.enable_notification(&mem) {
                        break;
                    }
                }
                if used && rq.needs_notification(&mem) {
                    irq.raise(VIRTIO_INT_USED);
                }
                drop(gate);
                if kq.wait(&mut evs, None).is_err() {
                    break;
                }
            }
        })?;
        waker.wake();
        self.waker = Some(waker);
        Ok(())
    }
    fn notify(&mut self, q: u16) {
        if q == 2 {
            if let Some(w) = &self.waker {
                w.wake();
            }
        }
    }
}

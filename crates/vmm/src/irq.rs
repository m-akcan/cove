//! Level-triggered interrupt lines into the in-kernel GIC.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

/// A virtio-mmio style interrupt: an InterruptStatus word whose non-zero
/// value drives a level-triggered SPI.
pub struct IrqLine {
    intid: u32,
    status: AtomicU32,
    lock: Mutex<bool>,
}

pub const VIRTIO_INT_USED: u32 = 1;
pub const VIRTIO_INT_CONFIG: u32 = 2;

impl IrqLine {
    pub fn new(intid: u32) -> Self {
        Self { intid, status: AtomicU32::new(0), lock: Mutex::new(false) }
    }

    pub fn intid(&self) -> u32 {
        self.intid
    }

    #[inline]
    pub fn status(&self) -> u32 {
        self.status.load(Ordering::Acquire)
    }

    #[inline]
    pub fn raise(&self, bits: u32) {
        self.status.fetch_or(bits, Ordering::AcqRel);
        self.update();
    }

    #[inline]
    pub fn ack(&self, bits: u32) {
        self.status.fetch_and(!bits, Ordering::AcqRel);
        self.update();
    }

    pub fn reset(&self) {
        self.status.store(0, Ordering::Release);
        self.update();
    }

    /// Recompute the line level under a lock so concurrent raise/ack can
    /// never leave the line asserted with a zero status (an IRQ storm).
    fn update(&self) {
        let mut level = self.lock.lock().unwrap();
        let want = self.status.load(Ordering::Acquire) != 0;
        if *level != want {
            if let Err(e) = hvf::gic_set_spi(self.intid, want) {
                log::error!("gic_set_spi({}): {e}", self.intid);
            }
            *level = want;
        }
    }
}

/// A plain level line driven by device state (e.g. the UART).
pub fn set_level(intid: u32, level: bool) {
    if let Err(e) = hvf::gic_set_spi(intid, level) {
        log::error!("gic_set_spi({intid}): {e}");
    }
}

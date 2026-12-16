//! virtio-mmio (version 2) transport and device trait.

pub mod balloon;
pub mod blk;
pub mod fs;
pub mod queue;
pub mod rng;
pub mod vsock;

use std::io;
use std::sync::{Arc, Mutex};

use crate::bus::MmioDevice;
use crate::irq::IrqLine;
use crate::memory::GuestMemory;
pub use queue::{Chain, Queue};

pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_RING_F_INDIRECT_DESC: u64 = 1 << 28;
pub const VIRTIO_RING_F_EVENT_IDX: u64 = 1 << 29;
pub const BASE_FEATURES: u64 = VIRTIO_F_VERSION_1 | VIRTIO_RING_F_INDIRECT_DESC | VIRTIO_RING_F_EVENT_IDX;

pub struct ActivateCtx {
    pub mem: Arc<GuestMemory>,
    pub queues: Vec<Queue>,
    pub irq: Arc<IrqLine>,
    pub features: u64,
}

pub trait VirtioDevice: Send {
    fn device_id(&self) -> u32;
    fn name(&self) -> &'static str;
    fn features(&self) -> u64;
    fn queue_sizes(&self) -> Vec<u16>;
    fn read_config(&self, offset: u64, data: &mut [u8]);
    fn write_config(&mut self, _offset: u64, _data: &[u8]) {}
    /// Called once the driver sets DRIVER_OK. Typically spawns a worker.
    fn activate(&mut self, ctx: ActivateCtx) -> io::Result<()>;
    /// Called on the vCPU thread for a QueueNotify write. Must be cheap.
    fn notify(&mut self, queue: u16);
    fn reset(&mut self) {}
}

/// Helper for config space reads from a byte image.
pub fn read_config_bytes(cfg: &[u8], offset: u64, data: &mut [u8]) {
    data.fill(0);
    let off = offset as usize;
    if off < cfg.len() {
        let n = data.len().min(cfg.len() - off);
        data[..n].copy_from_slice(&cfg[off..off + n]);
    }
}

pub struct MmioTransport {
    irq: Arc<IrqLine>,
    mem: Arc<GuestMemory>,
    st: Mutex<TransportState>,
}

struct TransportState {
    dev: Box<dyn VirtioDevice>,
    dev_feat_sel: u32,
    drv_feat_sel: u32,
    drv_features: u64,
    queue_sel: u32,
    queues: Vec<Queue>,
    status: u32,
    activated: bool,
}

const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

impl MmioTransport {
    pub fn new(dev: Box<dyn VirtioDevice>, irq: Arc<IrqLine>, mem: Arc<GuestMemory>) -> Self {
        let queues = dev.queue_sizes().into_iter().map(Queue::new).collect();
        Self {
            irq,
            mem,
            st: Mutex::new(TransportState {
                dev,
                dev_feat_sel: 0,
                drv_feat_sel: 0,
                drv_features: 0,
                queue_sel: 0,
                queues,
                status: 0,
                activated: false,
            }),
        }
    }
}

impl MmioDevice for MmioTransport {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let st = self.st.lock().unwrap();
        if offset >= 0x100 {
            st.dev.read_config(offset - 0x100, data);
            return;
        }
        let q = st.queues.get(st.queue_sel as usize);
        let v: u32 = match offset {
            0x000 => 0x7472_6976, // "virt"
            0x004 => 2,
            0x008 => st.dev.device_id(),
            0x00c => 0x534b_4946, // "SKIF"
            0x010 => {
                let f = st.dev.features() | VIRTIO_F_VERSION_1;
                match st.dev_feat_sel {
                    0 => f as u32,
                    1 => (f >> 32) as u32,
                    _ => 0,
                }
            }
            0x034 => q.map(|q| q.max_size as u32).unwrap_or(0),
            0x044 => q.map(|q| q.ready as u32).unwrap_or(0),
            0x060 => self.irq.status(),
            0x070 => st.status,
            0x0b0 | 0x0b4 => u32::MAX, // SHMLen: no shared memory regions
            0x0fc => 0,
            _ => 0,
        };
        let b = v.to_le_bytes();
        let n = data.len().min(4);
        data[..n].copy_from_slice(&b[..n]);
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let mut st = self.st.lock().unwrap();
        if offset >= 0x100 {
            st.dev.write_config(offset - 0x100, data);
            return;
        }
        let mut b = [0u8; 4];
        let n = data.len().min(4);
        b[..n].copy_from_slice(&data[..n]);
        let v = u32::from_le_bytes(b);
        let sel = st.queue_sel as usize;
        let lo = |x: u64, v: u32| (x & !0xffff_ffff) | v as u64;
        let hi = |x: u64, v: u32| (x & 0xffff_ffff) | ((v as u64) << 32);
        match offset {
            0x014 => st.dev_feat_sel = v,
            0x020 => {
                let sh = st.drv_feat_sel * 32;
                if sh < 64 {
                    st.drv_features = (st.drv_features & !(0xffff_ffffu64 << sh)) | ((v as u64) << sh);
                }
            }
            0x024 => st.drv_feat_sel = v,
            0x030 => st.queue_sel = v,
            0x038 => {
                if let Some(q) = st.queues.get_mut(sel) {
                    q.size = (v as u16).clamp(1, q.max_size);
                }
            }
            0x044 => {
                if let Some(q) = st.queues.get_mut(sel) {
                    q.ready = v == 1;
                }
            }
            0x050 => {
                if st.activated {
                    st.dev.notify(v as u16);
                }
            }
            0x064 => self.irq.ack(v),
            0x070 => {
                if v == 0 {
                    st.dev.reset();
                    for q in st.queues.iter_mut() {
                        q.reset();
                    }
                    st.status = 0;
                    st.drv_features = 0;
                    st.activated = false;
                    self.irq.reset();
                    return;
                }
                let mut v = v;
                if v & STATUS_FEATURES_OK != 0 && st.status & STATUS_FEATURES_OK == 0 {
                    let offered = st.dev.features() | VIRTIO_F_VERSION_1;
                    if st.drv_features & !offered != 0 || st.drv_features & VIRTIO_F_VERSION_1 == 0 {
                        log::warn!("{}: driver accepted unsupported features {:#x}", st.dev.name(), st.drv_features);
                        v &= !STATUS_FEATURES_OK;
                    }
                }
                st.status = v;
                if v & STATUS_DRIVER_OK != 0 && v & STATUS_FAILED == 0 && !st.activated {
                    let features = st.drv_features;
                    let event_idx = features & VIRTIO_RING_F_EVENT_IDX != 0;
                    let queues: Vec<Queue> = st
                        .queues
                        .iter()
                        .cloned()
                        .map(|mut q| {
                            q.event_idx = event_idx;
                            q
                        })
                        .collect();
                    let ctx = ActivateCtx { mem: self.mem.clone(), queues, irq: self.irq.clone(), features };
                    match st.dev.activate(ctx) {
                        Ok(()) => {
                            st.activated = true;
                            log::debug!("{}: activated (features {features:#x})", st.dev.name());
                        }
                        Err(e) => {
                            log::error!("{}: activation failed: {e}", st.dev.name());
                            st.status |= 0x40; // DEVICE_NEEDS_RESET
                        }
                    }
                }
            }
            0x080 => st.queues.get_mut(sel).map(|q| q.desc = lo(q.desc, v)).unwrap_or(()),
            0x084 => st.queues.get_mut(sel).map(|q| q.desc = hi(q.desc, v)).unwrap_or(()),
            0x090 => st.queues.get_mut(sel).map(|q| q.avail = lo(q.avail, v)).unwrap_or(()),
            0x094 => st.queues.get_mut(sel).map(|q| q.avail = hi(q.avail, v)).unwrap_or(()),
            0x0a0 => st.queues.get_mut(sel).map(|q| q.used = lo(q.used, v)).unwrap_or(()),
            0x0a4 => st.queues.get_mut(sel).map(|q| q.used = hi(q.used, v)).unwrap_or(()),
            _ => {}
        }
    }
}

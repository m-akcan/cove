//! Guest physical address map.
//!
//! ```text
//! 0x0800_0000  GICv3 distributor (64 KiB)
//! 0x0900_0000  16550 UART
//! 0x0A00_0000  virtio-mmio devices, 4 KiB apart
//! 0x0C00_0000  GICv3 redistributors (128 KiB per vCPU)
//! 0x4000_0000  RAM
//! ```

pub const GIC_DIST_BASE: u64 = 0x0800_0000;
pub const GIC_DIST_SIZE: u64 = 0x1_0000;
pub const GIC_REDIST_BASE: u64 = 0x0C00_0000;
pub const GIC_REDIST_STRIDE: u64 = 0x2_0000;

pub const UART_BASE: u64 = 0x0900_0000;
pub const UART_SIZE: u64 = 0x1000;

pub const VIRTIO_BASE: u64 = 0x0A00_0000;
pub const VIRTIO_STRIDE: u64 = 0x1000;
pub const VIRTIO_MAX: u32 = 32;

pub const RAM_BASE: u64 = 0x4000_0000;

/// GIC interrupt IDs (SPIs start at 32).
pub const SPI_BASE: u32 = 32;
pub const UART_INTID: u32 = SPI_BASE;
pub const VIRTIO_INTID_BASE: u32 = SPI_BASE + 1;

/// Host page size on Apple silicon. Memory return works at this granularity.
pub const HOST_PAGE: u64 = 16 * 1024;

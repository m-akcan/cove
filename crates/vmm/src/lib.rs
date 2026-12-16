//! Cove VMM: a small, idle-efficient arm64 virtual machine monitor built
//! directly on Hypervisor.framework.

pub mod bus;
pub mod devices;
pub mod event;
pub mod fdt;
pub mod irq;
pub mod layout;
pub mod memory;
pub mod vcpu;
pub mod virtio;
pub mod vm;

pub use vcpu::ExitKind;
pub use vm::{Trimmer, Vm, VmConfig};

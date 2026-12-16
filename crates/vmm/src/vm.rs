//! VM assembly: memory, GIC, devices, device tree, kernel, vCPUs.

use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use crate::bus::Bus;
use crate::devices::uart::Uart;
use crate::fdt::Fdt;
use crate::irq::IrqLine;
use crate::layout::*;
use crate::memory::GuestMemory;
use crate::vcpu::{self, ExitKind, VmState};
use crate::virtio::{MmioTransport, VirtioDevice};

pub struct VmConfig {
    pub cpus: usize,
    pub mem_bytes: u64,
    pub cmdline: String,
}

pub struct Vm {
    cfg: VmConfig,
    mem: Arc<GuestMemory>,
    bus: Bus,
    virtio: Vec<(u64, u32)>,
    state: Arc<VmState>,
}

impl Vm {
    pub fn new(cfg: VmConfig, console: Box<dyn Write + Send>) -> io::Result<Self> {
        let p = hvf::gic_params().map_err(io::Error::other)?;
        assert!(GIC_DIST_SIZE as usize >= p.dist_size);
        assert!(cfg.cpus as u64 * GIC_REDIST_STRIDE <= p.redist_region_size as u64);
        hvf::vm_create(None).map_err(io::Error::other)?;
        hvf::gic_create(GIC_DIST_BASE, GIC_REDIST_BASE).map_err(io::Error::other)?;

        let mem = Arc::new(GuestMemory::new(RAM_BASE, cfg.mem_bytes)?);
        mem.map_into_vm().map_err(io::Error::other)?;

        let mut bus = Bus::default();
        bus.insert(UART_BASE, UART_SIZE, Arc::new(Uart::new(UART_INTID, console)));
        let state = VmState::new(cfg.cpus);
        Ok(Self { cfg, mem, bus, virtio: Vec::new(), state })
    }

    pub fn memory(&self) -> Arc<GuestMemory> {
        self.mem.clone()
    }

    /// Handle for dropping the host-side double charge of guest RAM.
    pub fn trimmer(&self) -> Trimmer {
        Trimmer { mem: self.mem.clone(), state: self.state.clone() }
    }

    pub fn state(&self) -> Arc<VmState> {
        self.state.clone()
    }

    pub fn add_virtio(&mut self, dev: Box<dyn VirtioDevice>) {
        let i = self.virtio.len() as u32;
        assert!(i < VIRTIO_MAX);
        let base = VIRTIO_BASE + i as u64 * VIRTIO_STRIDE;
        let intid = VIRTIO_INTID_BASE + i;
        let irq = Arc::new(IrqLine::new(intid));
        let t = MmioTransport::new(dev, irq, self.mem.clone());
        self.bus.insert(base, VIRTIO_STRIDE, Arc::new(t));
        self.virtio.push((base, intid));
    }

    fn build_fdt(&self) -> Vec<u8> {
        let mut f = Fdt::new();
        f.begin("");
        f.prop_str("compatible", "linux,dummy-virt");
        f.prop_u32("#address-cells", 2);
        f.prop_u32("#size-cells", 2);
        f.prop_u32("interrupt-parent", 1);

        f.begin("chosen");
        f.prop_str("bootargs", &self.cfg.cmdline);
        f.prop_str("stdout-path", &format!("/uart@{UART_BASE:x}"));
        let mut seed = [0u8; 64];
        unsafe { libc::arc4random_buf(seed.as_mut_ptr().cast(), seed.len()) };
        f.prop("rng-seed", &seed);
        f.prop_u64("kaslr-seed", u64::from_ne_bytes(seed[..8].try_into().unwrap()));
        f.end();

        f.begin(&format!("memory@{RAM_BASE:x}"));
        f.prop_str("device_type", "memory");
        f.prop_reg(&[(RAM_BASE, self.cfg.mem_bytes)]);
        f.end();

        f.begin("cpus");
        f.prop_u32("#address-cells", 1);
        f.prop_u32("#size-cells", 0);
        for i in 0..self.cfg.cpus {
            f.begin(&format!("cpu@{:x}", vcpu::affinity(i)));
            f.prop_str("device_type", "cpu");
            f.prop_str("compatible", "arm,arm-v8");
            f.prop_str("enable-method", "psci");
            f.prop_u32("reg", vcpu::affinity(i));
            f.end();
        }
        f.end();

        f.begin("psci");
        f.prop_strs("compatible", &["arm,psci-1.0", "arm,psci-0.2"]);
        f.prop_str("method", "hvc");
        f.end();

        f.begin(&format!("intc@{GIC_DIST_BASE:x}"));
        f.prop_str("compatible", "arm,gic-v3");
        f.prop_u32("#interrupt-cells", 3);
        f.prop_u32("#address-cells", 2);
        f.prop_u32("#size-cells", 2);
        f.prop_empty("interrupt-controller");
        f.prop_u32("#redistributor-regions", 1);
        f.prop_reg(&[
            (GIC_DIST_BASE, GIC_DIST_SIZE),
            (GIC_REDIST_BASE, GIC_REDIST_STRIDE * self.cfg.cpus as u64),
        ]);
        f.prop_u32("phandle", 1);
        f.end();

        // PPIs: secure phys 13, non-secure phys 14, virt 11, hyp 10; level-high
        f.begin("timer");
        f.prop_str("compatible", "arm,armv8-timer");
        f.prop_cells("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]);
        f.prop_empty("always-on");
        f.end();

        f.begin(&format!("uart@{UART_BASE:x}"));
        f.prop_str("compatible", "ns16550a");
        f.prop_reg(&[(UART_BASE, UART_SIZE)]);
        f.prop_cells("interrupts", &[0, UART_INTID - SPI_BASE, 4]);
        f.prop_u32("clock-frequency", 1_843_200);
        f.end();

        for &(base, intid) in &self.virtio {
            f.begin(&format!("virtio_mmio@{base:x}"));
            f.prop_str("compatible", "virtio,mmio");
            f.prop_reg(&[(base, VIRTIO_STRIDE)]);
            f.prop_cells("interrupts", &[0, intid - SPI_BASE, 4]);
            f.prop_empty("dma-coherent");
            f.end();
        }
        f.end();
        f.finish()
    }

    /// Load an arm64 `Image`, build the DTB and run until the guest powers off.
    pub fn run(self, kernel: &Path) -> io::Result<ExitKind> {
        let image = std::fs::read(kernel)?;
        if image.len() < 64 || &image[56..60] != b"ARM\x64" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not an arm64 Image"));
        }
        let text_offset = u64::from_le_bytes(image[8..16].try_into().unwrap());
        let image_size = u64::from_le_bytes(image[16..24].try_into().unwrap()).max(image.len() as u64);
        let entry = RAM_BASE + text_offset;
        if image_size + (4 << 20) > self.cfg.mem_bytes {
            return Err(io::Error::other("not enough guest memory for the kernel"));
        }
        self.mem.write(entry, &image)?;
        drop(image);

        let dtb = self.build_fdt();
        let dtb_addr = (self.mem.end() - (2 << 20)) & !0x1f_ffff;
        self.mem.write(dtb_addr, &dtb)?;

        let bus = Arc::new(self.bus);
        let mut threads = Vec::new();
        for i in 0..self.cfg.cpus {
            let boot = (i == 0).then_some((entry, dtb_addr));
            threads.push(vcpu::spawn_vcpu(i, self.state.clone(), bus.clone(), boot));
        }
        let kind = self.state.wait_exit();
        for t in threads {
            let _ = t.join();
        }
        let _ = hvf::vm_destroy();
        Ok(kind)
    }
}

pub struct Trimmer {
    mem: Arc<GuestMemory>,
    state: Arc<VmState>,
}

impl Trimmer {
    /// Pause vCPUs, drain device threads, cycle the host view of guest RAM.
    /// Takes a few milliseconds; returns false if it had to give up.
    pub fn trim(&self) -> bool {
        if !self.state.pause_vcpus(std::time::Duration::from_millis(50)) {
            return false;
        }
        let ok = self.mem.trim_host_view(std::time::Duration::from_millis(20));
        self.state.resume_vcpus();
        ok
    }
}

//! vCPU threads: run loop, MMIO emulation, PSCI.
//!
//! With the in-kernel GIC, WFI and the virtual timer are handled entirely by
//! the macOS kernel, so an idle vCPU never returns to userspace. We only see
//! MMIO accesses, HVC (PSCI) calls and rare trapped system registers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use hvf::{Vcpu, reg, sys_reg};

use crate::bus::Bus;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitKind {
    PowerOff,
    Reboot,
    Crash,
}

#[derive(Clone, Copy)]
enum CpuSlot {
    Off,
    Pending { entry: u64, ctx: u64 },
    On,
}

pub struct VmState {
    pub shutdown: AtomicBool,
    exit: Mutex<Option<ExitKind>>,
    exit_cv: Condvar,
    vcpu_ids: Mutex<Vec<Option<u64>>>,
    slots: Mutex<Vec<CpuSlot>>,
    slots_cv: Condvar,
    pub vtimer_offset: AtomicU64,
    pub exits: AtomicU64,
    pause: AtomicBool,
    running: std::sync::atomic::AtomicUsize,
    parked: Mutex<usize>,
    park_cv: Condvar,
}

impl VmState {
    pub fn new(cpus: usize) -> Arc<Self> {
        Arc::new(Self {
            shutdown: AtomicBool::new(false),
            exit: Mutex::new(None),
            exit_cv: Condvar::new(),
            vcpu_ids: Mutex::new(vec![None; cpus]),
            slots: Mutex::new(vec![CpuSlot::Off; cpus]),
            slots_cv: Condvar::new(),
            vtimer_offset: AtomicU64::new(unsafe { hvf::mach_absolute_time() }),
            exits: AtomicU64::new(0),
            pause: AtomicBool::new(false),
            running: std::sync::atomic::AtomicUsize::new(0),
            parked: Mutex::new(0),
            park_cv: Condvar::new(),
        })
    }

    pub fn request_exit(&self, kind: ExitKind) {
        let mut e = self.exit.lock().unwrap();
        if e.is_none() {
            *e = Some(kind);
        }
        self.shutdown.store(true, Ordering::SeqCst);
        drop(e);
        self.exit_cv.notify_all();
        self.slots_cv.notify_all();
        let ids: Vec<u64> = self.vcpu_ids.lock().unwrap().iter().flatten().copied().collect();
        if !ids.is_empty() {
            let _ = hvf::vcpus_exit(&ids);
        }
    }

    /// Stop every running vCPU at its next exit and hold it there.
    /// Returns false (and resumes) if they don't all park within `timeout`.
    pub fn pause_vcpus(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        self.pause.store(true, Ordering::SeqCst);
        let mut parked = self.parked.lock().unwrap();
        loop {
            if *parked >= self.running.load(Ordering::SeqCst) {
                return true;
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || self.shutdown.load(Ordering::SeqCst) {
                drop(parked);
                self.resume_vcpus();
                return false;
            }
            let ids: Vec<u64> = self.vcpu_ids.lock().unwrap().iter().flatten().copied().collect();
            let _ = hvf::vcpus_exit(&ids);
            parked = self.park_cv.wait_timeout(parked, left.min(std::time::Duration::from_millis(2))).unwrap().0;
        }
    }

    pub fn resume_vcpus(&self) {
        let _g = self.parked.lock().unwrap();
        self.pause.store(false, Ordering::SeqCst);
        self.park_cv.notify_all();
    }

    fn park_if_paused(&self) {
        if !self.pause.load(Ordering::SeqCst) {
            return;
        }
        let mut parked = self.parked.lock().unwrap();
        *parked += 1;
        self.park_cv.notify_all();
        while self.pause.load(Ordering::SeqCst) && !self.shutdown.load(Ordering::SeqCst) {
            parked = self.park_cv.wait(parked).unwrap();
        }
        *parked -= 1;
    }

    pub fn wait_exit(&self) -> ExitKind {
        let mut e = self.exit.lock().unwrap();
        while e.is_none() {
            e = self.exit_cv.wait(e).unwrap();
        }
        e.unwrap()
    }
}

pub fn mpidr(index: usize) -> u64 {
    (1 << 31) | (((index / 16) as u64) << 8) | (index % 16) as u64
}
pub fn affinity(index: usize) -> u32 {
    ((((index / 16) as u32) << 8) | (index % 16) as u32) as u32
}
fn index_from_mpidr(m: u64) -> usize {
    (((m >> 8) & 0xff) * 16 + (m & 0xff)) as usize
}

// PSCI function IDs
const PSCI_VERSION: u32 = 0x8400_0000;
const PSCI_CPU_SUSPEND: u32 = 0xC400_0001;
const PSCI_CPU_OFF: u32 = 0x8400_0002;
const PSCI_CPU_ON: u32 = 0xC400_0003;
const PSCI_AFFINITY_INFO: u32 = 0xC400_0004;
const PSCI_MIGRATE_INFO_TYPE: u32 = 0x8400_0006;
const PSCI_SYSTEM_OFF: u32 = 0x8400_0008;
const PSCI_SYSTEM_RESET: u32 = 0x8400_0009;
const PSCI_FEATURES: u32 = 0x8400_000A;
const PSCI_SUCCESS: u64 = 0;
const PSCI_NOT_SUPPORTED: u64 = -1i64 as u64;
const PSCI_INVALID_PARAMS: u64 = -2i64 as u64;
const PSCI_ALREADY_ON: u64 = -4i64 as u64;

enum Flow {
    Continue,
    Off,
    Stop,
}

pub fn spawn_vcpu(
    index: usize,
    st: Arc<VmState>,
    bus: Arc<Bus>,
    boot: Option<(u64, u64)>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name(format!("vcpu{index}"))
        .spawn(move || {
            if let Err(e) = vcpu_main(index, &st, &bus, boot) {
                log::error!("vcpu{index}: {e}");
                st.request_exit(ExitKind::Crash);
            }
        })
        .expect("spawn vcpu thread")
}

fn vcpu_main(index: usize, st: &VmState, bus: &Bus, boot: Option<(u64, u64)>) -> Result<(), Box<dyn std::error::Error>> {
    let cpu = Vcpu::new()?;
    cpu.set_sys_reg(sys_reg::MPIDR_EL1, mpidr(index))?;
    cpu.set_vtimer_offset(st.vtimer_offset.load(Ordering::Relaxed))?;
    st.vcpu_ids.lock().unwrap()[index] = Some(cpu.id());
    if st.shutdown.load(Ordering::SeqCst) {
        return Ok(());
    }

    let mut start = boot;
    loop {
        let (entry, x0) = match start.take() {
            Some(b) => {
                st.slots.lock().unwrap()[index] = CpuSlot::On;
                b
            }
            None => {
                // wait for PSCI CPU_ON
                let mut slots = st.slots.lock().unwrap();
                loop {
                    if st.shutdown.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if let CpuSlot::Pending { entry, ctx } = slots[index] {
                        slots[index] = CpuSlot::On;
                        break (entry, ctx);
                    }
                    slots = st.slots_cv.wait(slots).unwrap();
                }
            }
        };
        cpu.set_reg(reg::PC, entry)?;
        cpu.set_reg(reg::x(0), x0)?;
        for r in 1..=3 {
            cpu.set_reg(reg::x(r), 0)?;
        }
        cpu.set_reg(reg::CPSR, 0x3c5)?; // EL1h, DAIF masked
        cpu.set_sys_reg(sys_reg::SCTLR_EL1, 0x30d0_0180)?; // MMU/caches off, RES1 bits

        st.running.fetch_add(1, Ordering::SeqCst);
        let flow = run_loop(index, &cpu, st, bus);
        st.running.fetch_sub(1, Ordering::SeqCst);
        st.park_cv.notify_all();
        match flow? {
            Flow::Off => {
                st.slots.lock().unwrap()[index] = CpuSlot::Off;
                st.slots_cv.notify_all();
                continue;
            }
            Flow::Stop => return Ok(()),
            Flow::Continue => unreachable!(),
        }
    }
}

fn run_loop(index: usize, cpu: &Vcpu, st: &VmState, bus: &Bus) -> Result<Flow, Box<dyn std::error::Error>> {
    let mut sysreg_warned = 0u32;
    loop {
        if st.shutdown.load(Ordering::Relaxed) {
            return Ok(Flow::Stop);
        }
        st.park_if_paused();
        let exit = cpu.run()?;
        st.exits.fetch_add(1, Ordering::Relaxed);
        match exit.reason {
            hvf::HV_EXIT_REASON_CANCELED => continue,
            hvf::HV_EXIT_REASON_VTIMER_ACTIVATED => {
                // Not expected with the in-kernel GIC, but handle it anyway.
                cpu.gic_set_redist_reg(hvf::gicr::ISPENDR0, 1 << hvf::GIC_INT_EL1_VIRTUAL_TIMER)?;
                cpu.set_vtimer_mask(false)?;
                continue;
            }
            hvf::HV_EXIT_REASON_EXCEPTION => {}
            r => return Err(format!("unexpected exit reason {r}").into()),
        }
        let syn = exit.exception.syndrome;
        let ec = (syn >> 26) & 0x3f;
        let iss = syn & 0x1ff_ffff;
        let flow = match ec {
            0x24 => {
                mmio(cpu, bus, iss, exit.exception.physical_address)?;
                advance(cpu)?;
                Flow::Continue
            }
            0x16 => psci(index, cpu, st)?,
            0x17 => {
                let f = psci(index, cpu, st)?;
                advance(cpu)?;
                f
            }
            0x18 => {
                // trapped MSR/MRS: reads as zero, writes ignored
                let read = iss & 1 == 1;
                let rt = ((iss >> 5) & 0x1f) as u32;
                if read && rt != 31 {
                    cpu.set_reg(reg::x(rt), 0)?;
                }
                if sysreg_warned < 8 {
                    sysreg_warned += 1;
                    log::debug!("vcpu{index}: trapped sysreg iss={iss:#x} read={read}");
                }
                advance(cpu)?;
                Flow::Continue
            }
            0x01 => {
                // WFI/WFE reaching userspace (no in-kernel GIC): just yield.
                std::thread::yield_now();
                advance(cpu)?;
                Flow::Continue
            }
            _ => {
                let pc = cpu.get_reg(reg::PC)?;
                return Err(format!("unhandled guest exception ec={ec:#x} iss={iss:#x} pc={pc:#x} far={:#x}", exit.exception.virtual_address).into());
            }
        };
        match flow {
            Flow::Continue => {}
            f => return Ok(f),
        }
    }
}

#[inline]
fn advance(cpu: &Vcpu) -> hvf::Result<()> {
    let pc = cpu.get_reg(reg::PC)?;
    cpu.set_reg(reg::PC, pc + 4)
}

fn mmio(cpu: &Vcpu, bus: &Bus, iss: u64, addr: u64) -> Result<(), Box<dyn std::error::Error>> {
    if (iss >> 24) & 1 == 0 {
        return Err(format!("MMIO access at {addr:#x} without valid syndrome (iss={iss:#x})").into());
    }
    let size = 1usize << ((iss >> 22) & 3);
    let sign_extend = (iss >> 21) & 1 == 1;
    let rt = ((iss >> 16) & 0x1f) as u32;
    let sf = (iss >> 15) & 1 == 1;
    let write = (iss >> 6) & 1 == 1;
    if write {
        let v = if rt == 31 { 0 } else { cpu.get_reg(reg::x(rt))? };
        let b = v.to_le_bytes();
        if !bus.write(addr, &b[..size]) {
            log::debug!("unhandled MMIO write {addr:#x} = {v:#x}");
        }
    } else {
        let mut b = [0u8; 8];
        if !bus.read(addr, &mut b[..size]) {
            log::debug!("unhandled MMIO read {addr:#x}");
        }
        let mut v = u64::from_le_bytes(b);
        if sign_extend {
            let shift = 64 - size * 8;
            v = (((v << shift) as i64) >> shift) as u64;
            if !sf {
                v &= 0xffff_ffff;
            }
        }
        if rt != 31 {
            cpu.set_reg(reg::x(rt), v)?;
        }
    }
    Ok(())
}

fn psci(_index: usize, cpu: &Vcpu, st: &VmState) -> Result<Flow, Box<dyn std::error::Error>> {
    let func = cpu.get_reg(reg::x(0))? as u32;
    let mut flow = Flow::Continue;
    let ret = match func {
        PSCI_VERSION => 0x0001_0000, // 1.0
        PSCI_MIGRATE_INFO_TYPE => 2,
        PSCI_CPU_SUSPEND => PSCI_SUCCESS,
        PSCI_CPU_OFF => {
            flow = Flow::Off;
            PSCI_SUCCESS
        }
        PSCI_CPU_ON | 0x8400_0003 => {
            let target = index_from_mpidr(cpu.get_reg(reg::x(1))?);
            let entry = cpu.get_reg(reg::x(2))?;
            let ctx = cpu.get_reg(reg::x(3))?;
            let mut slots = st.slots.lock().unwrap();
            match slots.get_mut(target) {
                None => PSCI_INVALID_PARAMS,
                Some(CpuSlot::Off) => {
                    slots[target] = CpuSlot::Pending { entry, ctx };
                    st.slots_cv.notify_all();
                    PSCI_SUCCESS
                }
                Some(_) => PSCI_ALREADY_ON,
            }
        }
        PSCI_AFFINITY_INFO | 0x8400_0004 => {
            let target = index_from_mpidr(cpu.get_reg(reg::x(1))?);
            match st.slots.lock().unwrap().get(target) {
                Some(CpuSlot::On) => 0,
                Some(CpuSlot::Pending { .. }) => 2,
                Some(CpuSlot::Off) => 1,
                None => PSCI_INVALID_PARAMS,
            }
        }
        PSCI_SYSTEM_OFF => {
            st.request_exit(ExitKind::PowerOff);
            flow = Flow::Stop;
            PSCI_SUCCESS
        }
        PSCI_SYSTEM_RESET => {
            st.request_exit(ExitKind::Reboot);
            flow = Flow::Stop;
            PSCI_SUCCESS
        }
        PSCI_FEATURES => {
            let f = cpu.get_reg(reg::x(1))? as u32;
            match f {
                PSCI_VERSION | PSCI_CPU_OFF | PSCI_CPU_ON | PSCI_AFFINITY_INFO | PSCI_SYSTEM_OFF
                | PSCI_SYSTEM_RESET | PSCI_FEATURES | PSCI_MIGRATE_INFO_TYPE => 0,
                _ => PSCI_NOT_SUPPORTED,
            }
        }
        _ => PSCI_NOT_SUPPORTED,
    };
    cpu.set_reg(reg::x(0), ret)?;
    Ok(flow)
}

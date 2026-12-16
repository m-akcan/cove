//! Minimal bindings to Apple's Hypervisor.framework for arm64 hosts.
//!
//! Only what Skiff needs is bound: VM + memory mapping, vCPUs, system
//! registers, the vtimer, and the in-kernel GICv3 (macOS 15+). With the
//! in-kernel GIC, WFI is handled inside the kernel, so idle vCPUs cost no
//! userspace CPU at all.

#![allow(non_camel_case_types)]

use std::ffi::c_void;
use std::fmt;

pub type hv_return_t = i32;
pub type hv_vcpu_t = u64;
pub type hv_ipa_t = u64;
pub type os_object_t = *mut c_void;

pub const HV_SUCCESS: hv_return_t = 0;

pub const HV_MEMORY_READ: u64 = 1 << 0;
pub const HV_MEMORY_WRITE: u64 = 1 << 1;
pub const HV_MEMORY_EXEC: u64 = 1 << 2;

pub const HV_EXIT_REASON_CANCELED: u32 = 0;
pub const HV_EXIT_REASON_EXCEPTION: u32 = 1;
pub const HV_EXIT_REASON_VTIMER_ACTIVATED: u32 = 2;
pub const HV_EXIT_REASON_UNKNOWN: u32 = 3;

pub const HV_INTERRUPT_TYPE_IRQ: u32 = 0;
pub const HV_INTERRUPT_TYPE_FIQ: u32 = 1;

pub const HV_IPA_GRANULE_4KB: u32 = 0;
pub const HV_IPA_GRANULE_16KB: u32 = 1;

/// General purpose registers (hv_reg_t).
pub mod reg {
    pub const X0: u32 = 0;
    pub const X1: u32 = 1;
    pub const X2: u32 = 2;
    pub const X3: u32 = 3;
    pub const PC: u32 = 31;
    pub const FPCR: u32 = 32;
    pub const FPSR: u32 = 33;
    pub const CPSR: u32 = 34;
    pub fn x(n: u32) -> u32 {
        debug_assert!(n <= 30);
        n
    }
}

/// System registers (hv_sys_reg_t).
pub mod sys_reg {
    pub const MPIDR_EL1: u16 = 0xc005;
    pub const SCTLR_EL1: u16 = 0xc080;
    pub const CNTV_CTL_EL0: u16 = 0xdf19;
    pub const CNTV_CVAL_EL0: u16 = 0xdf1a;
}

/// GIC redistributor registers (hv_gic_redistributor_reg_t).
pub mod gicr {
    pub const ISENABLER0: u32 = 0x10100;
    pub const ISPENDR0: u32 = 0x10200;
    pub const ICPENDR0: u32 = 0x10280;
}

pub const GIC_INT_EL1_VIRTUAL_TIMER: u32 = 27;
pub const GIC_INT_EL1_PHYSICAL_TIMER: u32 = 30;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct hv_vcpu_exit_exception_t {
    pub syndrome: u64,
    pub virtual_address: u64,
    pub physical_address: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct hv_vcpu_exit_t {
    pub reason: u32,
    pub exception: hv_vcpu_exit_exception_t,
}

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    pub fn hv_vm_config_create() -> os_object_t;
    pub fn hv_vm_config_get_max_ipa_size(bits: *mut u32) -> hv_return_t;
    pub fn hv_vm_config_set_ipa_size(cfg: os_object_t, bits: u32) -> hv_return_t;
    pub fn hv_vm_config_set_ipa_granule(cfg: os_object_t, granule: u32) -> hv_return_t;
    pub fn hv_vm_create(cfg: os_object_t) -> hv_return_t;
    pub fn hv_vm_destroy() -> hv_return_t;
    pub fn hv_vm_map(addr: *mut c_void, ipa: hv_ipa_t, size: usize, flags: u64) -> hv_return_t;
    pub fn hv_vm_unmap(ipa: hv_ipa_t, size: usize) -> hv_return_t;
    pub fn hv_vm_protect(ipa: hv_ipa_t, size: usize, flags: u64) -> hv_return_t;

    pub fn hv_vcpu_create(
        vcpu: *mut hv_vcpu_t,
        exit: *mut *mut hv_vcpu_exit_t,
        cfg: os_object_t,
    ) -> hv_return_t;
    pub fn hv_vcpu_destroy(vcpu: hv_vcpu_t) -> hv_return_t;
    pub fn hv_vcpu_run(vcpu: hv_vcpu_t) -> hv_return_t;
    pub fn hv_vcpus_exit(vcpus: *const hv_vcpu_t, count: u32) -> hv_return_t;
    pub fn hv_vcpu_get_reg(vcpu: hv_vcpu_t, reg: u32, value: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_reg(vcpu: hv_vcpu_t, reg: u32, value: u64) -> hv_return_t;
    pub fn hv_vcpu_get_sys_reg(vcpu: hv_vcpu_t, reg: u16, value: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_sys_reg(vcpu: hv_vcpu_t, reg: u16, value: u64) -> hv_return_t;
    pub fn hv_vcpu_set_pending_interrupt(vcpu: hv_vcpu_t, ty: u32, pending: bool) -> hv_return_t;
    pub fn hv_vcpu_get_vtimer_mask(vcpu: hv_vcpu_t, masked: *mut bool) -> hv_return_t;
    pub fn hv_vcpu_set_vtimer_mask(vcpu: hv_vcpu_t, masked: bool) -> hv_return_t;
    pub fn hv_vcpu_get_vtimer_offset(vcpu: hv_vcpu_t, off: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_set_vtimer_offset(vcpu: hv_vcpu_t, off: u64) -> hv_return_t;
    pub fn hv_vcpu_get_exec_time(vcpu: hv_vcpu_t, time: *mut u64) -> hv_return_t;
    pub fn hv_vcpu_get_wait_for_interrupt_time(vcpu: hv_vcpu_t, time: *mut u64) -> hv_return_t;

    pub fn hv_gic_config_create() -> os_object_t;
    pub fn hv_gic_config_set_distributor_base(cfg: os_object_t, base: hv_ipa_t) -> hv_return_t;
    pub fn hv_gic_config_set_redistributor_base(cfg: os_object_t, base: hv_ipa_t) -> hv_return_t;
    pub fn hv_gic_config_set_msi_region_base(cfg: os_object_t, base: hv_ipa_t) -> hv_return_t;
    pub fn hv_gic_config_set_msi_interrupt_range(cfg: os_object_t, base: u32, count: u32) -> hv_return_t;
    pub fn hv_gic_create(cfg: os_object_t) -> hv_return_t;
    pub fn hv_gic_set_spi(intid: u32, level: bool) -> hv_return_t;
    pub fn hv_gic_get_distributor_size(size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_distributor_base_alignment(align: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_region_size(size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_size(size: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_redistributor_base_alignment(align: *mut usize) -> hv_return_t;
    pub fn hv_gic_get_spi_interrupt_range(base: *mut u32, count: *mut u32) -> hv_return_t;
    pub fn hv_gic_get_redistributor_reg(vcpu: hv_vcpu_t, reg: u32, value: *mut u64) -> hv_return_t;
    pub fn hv_gic_set_redistributor_reg(vcpu: hv_vcpu_t, reg: u32, value: u64) -> hv_return_t;

    fn os_release(obj: *mut c_void);
    pub fn mach_absolute_time() -> u64;
    pub fn mach_continuous_time() -> u64;
}

/// Error from a Hypervisor.framework call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct HvError {
    pub call: &'static str,
    pub code: hv_return_t,
}

impl HvError {
    pub fn name(&self) -> &'static str {
        match self.code as u32 {
            0xfae94001 => "HV_ERROR",
            0xfae94002 => "HV_BUSY",
            0xfae94003 => "HV_BAD_ARGUMENT",
            0xfae94004 => "HV_ILLEGAL_GUEST_STATE",
            0xfae94005 => "HV_NO_RESOURCES",
            0xfae94006 => "HV_NO_DEVICE",
            0xfae94007 => "HV_DENIED",
            0xfae94008 => "HV_EXISTS",
            0xfae9400f => "HV_UNSUPPORTED",
            _ => "HV_UNKNOWN",
        }
    }
}

impl fmt::Debug for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {} ({:#x})", self.call, self.name(), self.code as u32)
    }
}
impl fmt::Display for HvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)?;
        if self.name() == "HV_DENIED" {
            write!(f, " — binary is missing the com.apple.security.hypervisor entitlement (run `make sign`)")?;
        }
        Ok(())
    }
}
impl std::error::Error for HvError {}

pub type Result<T> = std::result::Result<T, HvError>;

#[inline]
pub fn check(call: &'static str, code: hv_return_t) -> Result<()> {
    if code == HV_SUCCESS { Ok(()) } else { Err(HvError { call, code }) }
}

/// GIC layout reported by the framework.
#[derive(Debug, Clone, Copy)]
pub struct GicParams {
    pub dist_size: usize,
    pub dist_align: usize,
    pub redist_region_size: usize,
    pub redist_size: usize,
    pub redist_align: usize,
    pub spi_base: u32,
    pub spi_count: u32,
}

pub fn gic_params() -> Result<GicParams> {
    let mut p = GicParams {
        dist_size: 0,
        dist_align: 0,
        redist_region_size: 0,
        redist_size: 0,
        redist_align: 0,
        spi_base: 0,
        spi_count: 0,
    };
    unsafe {
        check("hv_gic_get_distributor_size", hv_gic_get_distributor_size(&mut p.dist_size))?;
        check("hv_gic_get_distributor_base_alignment", hv_gic_get_distributor_base_alignment(&mut p.dist_align))?;
        check("hv_gic_get_redistributor_region_size", hv_gic_get_redistributor_region_size(&mut p.redist_region_size))?;
        check("hv_gic_get_redistributor_size", hv_gic_get_redistributor_size(&mut p.redist_size))?;
        check("hv_gic_get_redistributor_base_alignment", hv_gic_get_redistributor_base_alignment(&mut p.redist_align))?;
        check("hv_gic_get_spi_interrupt_range", hv_gic_get_spi_interrupt_range(&mut p.spi_base, &mut p.spi_count))?;
    }
    Ok(p)
}

/// Create the (process-global) VM.
pub fn vm_create(ipa_bits: Option<u32>) -> Result<()> {
    unsafe {
        let cfg = hv_vm_config_create();
        if let Some(bits) = ipa_bits {
            check("hv_vm_config_set_ipa_size", hv_vm_config_set_ipa_size(cfg, bits))?;
        }
        let r = hv_vm_create(cfg);
        os_release(cfg);
        check("hv_vm_create", r)
    }
}

pub fn vm_destroy() -> Result<()> {
    unsafe { check("hv_vm_destroy", hv_vm_destroy()) }
}

/// # Safety
/// `host` must point to `size` bytes that stay mapped while the guest may touch them.
pub unsafe fn vm_map(host: *mut u8, ipa: u64, size: usize, flags: u64) -> Result<()> {
    unsafe { check("hv_vm_map", hv_vm_map(host.cast(), ipa, size, flags)) }
}

pub fn vm_unmap(ipa: u64, size: usize) -> Result<()> {
    unsafe { check("hv_vm_unmap", hv_vm_unmap(ipa, size)) }
}

/// Create the in-kernel GICv3. Must be called after `vm_create` and before vCPUs are created.
pub fn gic_create(dist_base: u64, redist_base: u64) -> Result<()> {
    unsafe {
        let cfg = hv_gic_config_create();
        check("hv_gic_config_set_distributor_base", hv_gic_config_set_distributor_base(cfg, dist_base))?;
        check("hv_gic_config_set_redistributor_base", hv_gic_config_set_redistributor_base(cfg, redist_base))?;
        let r = hv_gic_create(cfg);
        os_release(cfg);
        check("hv_gic_create", r)
    }
}

/// Raise or lower a shared peripheral interrupt line. Callable from any thread.
#[inline]
pub fn gic_set_spi(intid: u32, level: bool) -> Result<()> {
    unsafe { check("hv_gic_set_spi", hv_gic_set_spi(intid, level)) }
}

/// A vCPU. Not `Send`: Hypervisor.framework requires every vCPU call to come
/// from the thread that created it.
pub struct Vcpu {
    id: hv_vcpu_t,
    exit: *const hv_vcpu_exit_t,
}

impl Vcpu {
    pub fn new() -> Result<Self> {
        let mut id = 0;
        let mut exit = std::ptr::null_mut();
        unsafe { check("hv_vcpu_create", hv_vcpu_create(&mut id, &mut exit, std::ptr::null_mut()))? };
        Ok(Self { id, exit })
    }
    #[inline]
    pub fn id(&self) -> hv_vcpu_t {
        self.id
    }
    #[inline]
    pub fn run(&self) -> Result<hv_vcpu_exit_t> {
        unsafe {
            check("hv_vcpu_run", hv_vcpu_run(self.id))?;
            Ok(*self.exit)
        }
    }
    #[inline]
    pub fn get_reg(&self, r: u32) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_vcpu_get_reg", hv_vcpu_get_reg(self.id, r, &mut v))? };
        Ok(v)
    }
    #[inline]
    pub fn set_reg(&self, r: u32, v: u64) -> Result<()> {
        unsafe { check("hv_vcpu_set_reg", hv_vcpu_set_reg(self.id, r, v)) }
    }
    #[inline]
    pub fn get_sys_reg(&self, r: u16) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_vcpu_get_sys_reg", hv_vcpu_get_sys_reg(self.id, r, &mut v))? };
        Ok(v)
    }
    #[inline]
    pub fn set_sys_reg(&self, r: u16, v: u64) -> Result<()> {
        unsafe { check("hv_vcpu_set_sys_reg", hv_vcpu_set_sys_reg(self.id, r, v)) }
    }
    pub fn set_vtimer_mask(&self, masked: bool) -> Result<()> {
        unsafe { check("hv_vcpu_set_vtimer_mask", hv_vcpu_set_vtimer_mask(self.id, masked)) }
    }
    pub fn vtimer_offset(&self) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_vcpu_get_vtimer_offset", hv_vcpu_get_vtimer_offset(self.id, &mut v))? };
        Ok(v)
    }
    pub fn set_vtimer_offset(&self, off: u64) -> Result<()> {
        unsafe { check("hv_vcpu_set_vtimer_offset", hv_vcpu_set_vtimer_offset(self.id, off)) }
    }
    pub fn exec_time(&self) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_vcpu_get_exec_time", hv_vcpu_get_exec_time(self.id, &mut v))? };
        Ok(v)
    }
    pub fn wfi_time(&self) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_vcpu_get_wait_for_interrupt_time", hv_vcpu_get_wait_for_interrupt_time(self.id, &mut v))? };
        Ok(v)
    }
    pub fn gic_set_redist_reg(&self, r: u32, v: u64) -> Result<()> {
        unsafe { check("hv_gic_set_redistributor_reg", hv_gic_set_redistributor_reg(self.id, r, v)) }
    }
    pub fn gic_get_redist_reg(&self, r: u32) -> Result<u64> {
        let mut v = 0;
        unsafe { check("hv_gic_get_redistributor_reg", hv_gic_get_redistributor_reg(self.id, r, &mut v))? };
        Ok(v)
    }
}

impl Drop for Vcpu {
    fn drop(&mut self) {
        unsafe {
            hv_vcpu_destroy(self.id);
        }
    }
}

/// Force the given vCPUs out of `hv_vcpu_run`. Callable from any thread.
pub fn vcpus_exit(ids: &[hv_vcpu_t]) -> Result<()> {
    unsafe { check("hv_vcpus_exit", hv_vcpus_exit(ids.as_ptr(), ids.len() as u32)) }
}

/// mach_absolute_time ticks per second (24 MHz on Apple silicon).
pub fn timebase_hz() -> u64 {
    #[repr(C)]
    struct Info {
        numer: u32,
        denom: u32,
    }
    unsafe extern "C" {
        fn mach_timebase_info(info: *mut Info) -> i32;
    }
    let mut i = Info { numer: 0, denom: 0 };
    unsafe { mach_timebase_info(&mut i) };
    // ticks * numer/denom = ns  =>  hz = 1e9 * denom / numer
    1_000_000_000u64 * i.denom as u64 / i.numer as u64
}

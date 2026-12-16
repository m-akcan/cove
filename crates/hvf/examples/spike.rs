//! Spike: prove HVF + in-kernel GIC + exits + memory-return behaviour on this host.
use hvf::*;
use std::time::Instant;

fn footprint() -> u64 {
    // task_vm_info.phys_footprint via TASK_VM_INFO (flavor 22)
    #[repr(C)]
    struct TaskVmInfo { data: [u64; 64] }
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut u64, count: *mut u32) -> i32;
    }
    let mut info = TaskVmInfo { data: [0; 64] };
    let mut count: u32 = (std::mem::size_of::<TaskVmInfo>() / 4) as u32;
    unsafe { task_info(mach_task_self(), 22, info.data.as_mut_ptr(), &mut count) };
    // phys_footprint is field index 18 (u64 slots: virtual_size,region_count(int)+page_size(int)... ) -> use offset 72 bytes
    let bytes: &[u8] = unsafe { std::slice::from_raw_parts(info.data.as_ptr() as *const u8, 512) };
    u64::from_ne_bytes(bytes[144..152].try_into().unwrap())
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let mut max = 0; unsafe { hv_vm_config_get_max_ipa_size(&mut max) };
    println!("max IPA bits: {max}, timebase {} Hz", timebase_hz());
    vm_create(None)?;
    let p = gic_params()?;
    println!("gic params: {p:?}");
    gic_create(0x0800_0000, 0x0810_0000)?;
    println!("in-kernel GICv3 created");

    let size = 16 << 20;
    let mem = unsafe { libc_mmap(size) };
    let code: [u32; 7] = [0xD2824680, 0xD2A12001, 0xF9000020, 0xD4000002, 0xD503207F, 0xD4000022, 0x14000000];
    for (i, w) in code.iter().enumerate() { unsafe { (mem as *mut u32).add(i).write(*w) }; }
    unsafe { vm_map(mem, 0x4000_0000, size, HV_MEMORY_READ | HV_MEMORY_WRITE | HV_MEMORY_EXEC)? };

    let cpu = Vcpu::new()?;
    cpu.set_reg(reg::PC, 0x4000_0000)?;
    cpu.set_reg(reg::CPSR, 0x3c5)?;
    for _ in 0..6 {
        let t = Instant::now();
        let e = cpu.run()?;
        let ec = (e.exception.syndrome >> 26) & 0x3f;
        println!("exit reason={} ec={:#x} ipa={:#x} after {:?}", e.reason, ec, e.exception.physical_address, t.elapsed());
        match (e.reason, ec) {
            (HV_EXIT_REASON_EXCEPTION, 0x24) => {
                println!("  MMIO write value={:#x}", cpu.get_reg(reg::x(0))?);
                let pc = cpu.get_reg(reg::PC)?; cpu.set_reg(reg::PC, pc + 4)?;
            }
            (HV_EXIT_REASON_EXCEPTION, 0x16) => {
                let imm = e.exception.syndrome & 0xffff;
                println!("  HVC #{imm}");
                if imm == 0 {
                    // arm vtimer 100 ms in the future, then guest executes WFI
                    let off = cpu.vtimer_offset()?;
                    let now = unsafe { mach_absolute_time() } - off;
                    cpu.set_sys_reg(sys_reg::CNTV_CVAL_EL0, now + timebase_hz() / 10)?;
                    cpu.set_sys_reg(sys_reg::CNTV_CTL_EL0, 1)?;
                } else { break; }
            }
            (HV_EXIT_REASON_VTIMER_ACTIVATED, _) => {
                println!("  vtimer fired; injecting PPI 27 via GICR_ISPENDR0");
                let r = cpu.gic_set_redist_reg(gicr::ISPENDR0, 1 << 27);
                println!("  inject result: {r:?}; disabling timer");
                cpu.set_sys_reg(sys_reg::CNTV_CTL_EL0, 0)?;
                cpu.set_vtimer_mask(false)?;
            }
            (HV_EXIT_REASON_EXCEPTION, 0x01) => {
                println!("  WFI trapped to userspace");
                let pc = cpu.get_reg(reg::PC)?; cpu.set_reg(reg::PC, pc + 4)?;
            }
            _ => {}
        }
    }
    println!("exec_time={} wfi_time={:?}", cpu.exec_time()?, cpu.wfi_time());

    // memory return experiment
    let sz = 256usize << 20;
    for (name, advice) in [("MADV_FREE_REUSABLE", 7), ("MADV_DONTNEED", 4), ("MADV_FREE", 5)] {
        let m = unsafe { libc_mmap(sz) };
        unsafe { vm_map(m, 0x1_0000_0000, sz, HV_MEMORY_READ | HV_MEMORY_WRITE)? };
        unsafe { std::ptr::write_bytes(m, 1, sz) };
        let a = footprint();
        unsafe { madvise(m.cast(), sz, advice) };
        let b = footprint();
        unsafe { std::ptr::write_bytes(m, 2, sz / 2) };
        let c = footprint();
        println!("{name}: touched={}MB after_advise={}MB after_retouch_half={}MB", a >> 20, b >> 20, c >> 20);
        vm_unmap(0x1_0000_0000, sz)?;
        unsafe { munmap(m.cast(), sz) };
    }
    // remap trick: unmap stage2, overwrite with fresh zero-fill, remap
    let m = unsafe { libc_mmap(sz) };
    unsafe { vm_map(m, 0x1_0000_0000, sz, HV_MEMORY_READ | HV_MEMORY_WRITE)? };
    unsafe { std::ptr::write_bytes(m, 1, sz) };
    let a = footprint();
    vm_unmap(0x1_0000_0000, sz)?;
    let r = unsafe { mmap(m.cast(), sz, 3, 0x1002 | 0x10, -1, 0) }; // MAP_ANON|MAP_PRIVATE|MAP_FIXED
    assert_eq!(r as usize, m as usize);
    unsafe { vm_map(m, 0x1_0000_0000, sz, HV_MEMORY_READ | HV_MEMORY_WRITE)? };
    let t = Instant::now();
    let b = footprint();
    println!("REMAP_FIXED: touched={}MB after={}MB ({:?})", a >> 20, b >> 20, t.elapsed());
    Ok(())
}

unsafe extern "C" {
    fn mmap(addr: *mut std::ffi::c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut std::ffi::c_void;
    fn munmap(addr: *mut std::ffi::c_void, len: usize) -> i32;
    fn madvise(addr: *mut std::ffi::c_void, len: usize, advice: i32) -> i32;
}
unsafe fn libc_mmap(size: usize) -> *mut u8 {
    unsafe { mmap(std::ptr::null_mut(), size, 3, 0x1002, -1, 0) as *mut u8 }
}

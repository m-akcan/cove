//! Does phys_footprint count guest-touched RAM once? Host-touch 256 MiB,
//! guest-touch 256 MiB, then discard the guest-touched range.
use hvf::reg;

fn fp() -> u64 {
    vmm_footprint() >> 20
}
fn vmm_footprint() -> u64 {
    unsafe extern "C" {
        fn mach_task_self() -> u32;
        fn task_info(task: u32, flavor: u32, info: *mut u8, count: *mut u32) -> i32;
    }
    let mut d = [0u8; 512];
    let mut count: u32 = 128;
    unsafe { task_info(mach_task_self(), 22, d.as_mut_ptr(), &mut count) };
    u64::from_ne_bytes(d[144..152].try_into().unwrap())
}

fn main() {
    const MB: u64 = 1 << 20;
    let base = vmm::layout::RAM_BASE;
    hvf::vm_create(None).unwrap();
    let mem = vmm::memory::GuestMemory::new(base, 2048 * MB).unwrap();
    mem.map_into_vm().unwrap();
    let show = |what: &str| println!("{what:<28} footprint {:>4} MiB   mincore {:>4} MiB", fp(), mem.resident_bytes() / MB);
    show("mapped 2 GiB");

    // host touch: 256 MiB at +512 MiB
    for off in (512 * MB..768 * MB).step_by(16384) {
        mem.write(base + off, &[1u8]).unwrap();
    }
    show("host touched 256 MiB");

    // guest touch: 256 MiB at +1 GiB, one store per 16 KiB page
    // loop: str x2,[x0]; add x0,x0,#0x4000; cmp x0,x1; b.lo loop; hvc #0
    let code: [u32; 5] = [0xf9000002, 0x91401000, 0xeb01001f, 0x54ffffa3, 0xd4000002];
    for (i, w) in code.iter().enumerate() {
        mem.write(base + 4 * i as u64, &w.to_le_bytes()).unwrap();
    }
    let cpu = hvf::Vcpu::new().unwrap();
    cpu.set_reg(reg::PC, base).unwrap();
    cpu.set_reg(reg::CPSR, 0x3c5).unwrap();
    cpu.set_reg(reg::x(0), base + 1024 * MB).unwrap();
    cpu.set_reg(reg::x(1), base + 1280 * MB).unwrap();
    cpu.set_reg(reg::x(2), 7).unwrap();
    let e = cpu.run().unwrap();
    println!("  (guest exit reason {} ec {:#x})", e.reason, (e.exception.syndrome >> 26) & 0x3f);
    show("guest touched 256 MiB");

    // DMA path: preadv from a file straight into guest RAM (what virtio-blk does)
    {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::open(std::env::args().nth(1).expect("file to read")).unwrap();
        let iov = libc::iovec { iov_base: mem.ptr(base + 1536 * MB, 64 << 20).unwrap().cast(), iov_len: 64 << 20 };
        let n = unsafe { libc::preadv(f.as_raw_fd(), &iov, 1, 0) };
        println!("  (preadv read {} MiB)", n as u64 / MB);
    }
    show("preadv 64 MiB into guest");
    // overlap: host writes into pages the guest already touched (virtio buffers)
    for off in (1024 * MB..1280 * MB).step_by(16384) {
        mem.write(base + off + 8, &[2u8]).unwrap();
    }
    show("host wrote guest-touched 256M");
    {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::open(std::env::args().nth(1).unwrap()).unwrap();
        let iov = libc::iovec { iov_base: mem.ptr(base + 1024 * MB, 64 << 20).unwrap().cast(), iov_len: 64 << 20 };
        unsafe { libc::preadv(f.as_raw_fd(), &iov, 1, 0) };
    }
    show("preadv into guest-touched 64M");
    // and the reverse: guest touches pages the host wrote first
    cpu.set_reg(reg::PC, base).unwrap();
    cpu.set_reg(reg::x(0), base + 512 * MB).unwrap();
    cpu.set_reg(reg::x(1), base + 768 * MB).unwrap();
    let _ = cpu.run().unwrap();
    show("guest touched host-touched 256M");
    // remove host pmap entries (keep the data), see if the double charge goes away
    let hp = mem.ptr(base + 512 * MB, 1 << 20).unwrap();
    unsafe {
        libc::mprotect(hp.cast(), (1024 << 20) as usize, libc::PROT_NONE);
        libc::mprotect(hp.cast(), (1024 << 20) as usize, libc::PROT_READ | libc::PROT_WRITE);
    }
    show("after mprotect NONE->RW 1G");
    let mut v = [0u8; 9];
    mem.read(base + 1100 * MB, &mut v).unwrap();
    println!("  data intact? guest wrote 7 @0, host 2 @8 -> {:?}", (v[0], v[8]));
    cpu.set_reg(reg::PC, base).unwrap();
    cpu.set_reg(reg::x(0), base + 1024 * MB).unwrap();
    cpu.set_reg(reg::x(1), base + 1280 * MB).unwrap();
    cpu.set_reg(reg::x(2), 9).unwrap();
    let e = cpu.run().unwrap();
    println!("  guest rerun exit reason {} ec {:#x}", e.reason, (e.exception.syndrome >> 26) & 0x3f);
    show("guest re-touched 256M");
    mem.read(base + 1024 * MB, &mut v).unwrap();
    println!("  host sees guest's new value 9? -> {}", v[0]);
    mem.discard(base + 1024 * MB, 256 * MB).unwrap();
    show("discarded guest range");
    mem.discard(base + 512 * MB, 256 * MB).unwrap();
    show("discarded host range");
}

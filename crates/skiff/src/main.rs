mod logger;

use std::path::PathBuf;
use vmm::{Vm, VmConfig};

fn main() {
    logger::init();
    let args: Vec<String> = std::env::args().collect();
    let mut kernel = PathBuf::from("guest/out/Image");
    let mut disks: Vec<(PathBuf, bool)> = Vec::new();
    let mut cpus = 2;
    let mut mem_mb = 1024u64;
    let mut cmdline = String::from("console=ttyS0 earlycon=uart8250,mmio,0x9000000 panic=-1");
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--kernel" => { kernel = args[i + 1].clone().into(); i += 1; }
            "--disk" => { disks.push((args[i + 1].clone().into(), false)); i += 1; }
            "--disk-ro" => { disks.push((args[i + 1].clone().into(), true)); i += 1; }
            "--cpus" => { cpus = args[i + 1].parse().unwrap(); i += 1; }
            "--mem" => { mem_mb = args[i + 1].parse().unwrap(); i += 1; }
            "--cmdline" => { cmdline = args[i + 1].clone(); i += 1; }
            a => { eprintln!("unknown arg {a}"); std::process::exit(2); }
        }
        i += 1;
    }
    let mut vm = Vm::new(VmConfig { cpus, mem_bytes: mem_mb << 20, cmdline }, Box::new(std::io::stdout())).expect("vm");
    vm.add_virtio(Box::new(vmm::virtio::rng::Rng::default()));
    for (n, (p, ro)) in disks.iter().enumerate() {
        vm.add_virtio(Box::new(vmm::virtio::blk::Blk::open(p, *ro, &format!("vd{}", (b'a' + n as u8) as char)).expect("disk")));
    }
    let t = std::time::Instant::now();
    let r = vm.run(&kernel);
    eprintln!("vm exited: {r:?} after {:?}", t.elapsed());
}

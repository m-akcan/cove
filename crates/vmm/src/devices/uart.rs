//! A minimal 16550A UART (TX + THRE interrupt). Output goes to a sink.

use std::io::Write;
use std::sync::Mutex;

use crate::bus::MmioDevice;
use crate::irq::set_level;

pub struct Uart {
    intid: u32,
    st: Mutex<State>,
}

struct State {
    ier: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlm: u8,
    thri_pending: bool,
    level: bool,
    line: Vec<u8>,
    sink: Box<dyn Write + Send>,
}

const IER_THRI: u8 = 0x02;
const LCR_DLAB: u8 = 0x80;

impl Uart {
    pub fn new(intid: u32, sink: Box<dyn Write + Send>) -> Self {
        Self {
            intid,
            st: Mutex::new(State {
                ier: 0,
                lcr: 0x03,
                mcr: 0,
                scr: 0,
                dll: 0x0c,
                dlm: 0,
                thri_pending: false,
                level: false,
                line: Vec::with_capacity(256),
                sink,
            }),
        }
    }

    fn update_irq(&self, st: &mut State) {
        let lvl = st.thri_pending && st.ier & IER_THRI != 0;
        if lvl != st.level {
            st.level = lvl;
            set_level(self.intid, lvl);
        }
    }
}

impl MmioDevice for Uart {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let mut st = self.st.lock().unwrap();
        let dlab = st.lcr & LCR_DLAB != 0;
        let v = match offset {
            0 if dlab => st.dll,
            0 => 0,
            1 if dlab => st.dlm,
            1 => st.ier,
            2 => {
                // IIR: FIFOs enabled (0xc0) + interrupt id
                if st.thri_pending && st.ier & IER_THRI != 0 {
                    st.thri_pending = false;
                    self.update_irq(&mut st);
                    0xc2
                } else {
                    0xc1
                }
            }
            3 => st.lcr,
            4 => st.mcr,
            5 => 0x60, // THRE | TEMT, never any RX data
            6 => 0xb0, // DCD | DSR | CTS
            7 => st.scr,
            _ => 0,
        };
        data.fill(0);
        data[0] = v;
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let v = data[0];
        let mut st = self.st.lock().unwrap();
        let dlab = st.lcr & LCR_DLAB != 0;
        match offset {
            0 if dlab => st.dll = v,
            0 => {
                st.line.push(v);
                if v == b'\n' || st.line.len() >= 4096 {
                    let line = std::mem::take(&mut st.line);
                    let _ = st.sink.write_all(&line);
                    let _ = st.sink.flush();
                    st.line = line;
                    st.line.clear();
                }
                st.thri_pending = true;
                self.update_irq(&mut st);
            }
            1 if dlab => st.dlm = v,
            1 => {
                let was = st.ier & IER_THRI;
                st.ier = v & 0x0f;
                if was == 0 && st.ier & IER_THRI != 0 {
                    st.thri_pending = true;
                }
                self.update_irq(&mut st);
            }
            3 => st.lcr = v,
            4 => st.mcr = v,
            7 => st.scr = v,
            _ => {}
        }
    }
}

//! File change events for bind mounts (inotify inside containers).
//!
//! Linux sees edits made on the Mac through virtio-fs, but no inotify event
//! fires for them, so file watchers in containers miss them. The guest
//! reports which Mac folders running containers bind-mount; this watches
//! just those with FSEvents and hands changed paths to the guest agent,
//! which nudges each file so the guest kernel raises IN_MODIFY (see
//! `nudge` in the agent and the NUDGE_* constants in vmm's fs.rs).
//!
//! Changes made by this process, which are the writes containers make
//! through virtio-fs, are left out (IgnoreSelf): Linux already reported those.
//! With no bind mounts there is no stream at all.

use std::collections::BTreeSet;
use std::ffi::{c_void, CString};
use std::sync::{Arc, Mutex};

type Callback = Arc<dyn Fn(Vec<String>) + Send + Sync>;

#[allow(non_camel_case_types)]
type FSEventStreamRef = *mut c_void;

#[repr(C)]
struct FSEventStreamContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: *const c_void,
        callback: extern "C" fn(FSEventStreamRef, *mut c_void, usize, *mut c_void, *const u32, *const u64),
        context: *const FSEventStreamContext,
        paths: *const c_void,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> FSEventStreamRef;
    fn FSEventStreamSetDispatchQueue(stream: FSEventStreamRef, queue: *mut c_void);
    fn FSEventStreamStart(stream: FSEventStreamRef) -> u8;
    fn FSEventStreamStop(stream: FSEventStreamRef);
    fn FSEventStreamInvalidate(stream: FSEventStreamRef);
    fn FSEventStreamRelease(stream: FSEventStreamRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(alloc: *const c_void, s: *const i8, encoding: u32) -> *const c_void;
    fn CFArrayCreate(alloc: *const c_void, values: *const *const c_void, n: isize, callbacks: *const c_void) -> *const c_void;
    fn CFRelease(cf: *const c_void);
    static kCFTypeArrayCallBacks: c_void;
}

unsafe extern "C" {
    fn dispatch_queue_create(label: *const i8, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(obj: *mut c_void);
}

/// FSEvents calls this once the stream is gone and no callback can run.
extern "C" fn release_ctx(info: *const c_void) {
    drop(unsafe { Box::from_raw(info as *mut Callback) });
}

const UTF8: u32 = 0x0800_0100;
const SINCE_NOW: u64 = u64::MAX;
const FLAG_NO_DEFER: u32 = 0x02;
const FLAG_IGNORE_SELF: u32 = 0x08;
const FLAG_FILE_EVENTS: u32 = 0x10;
/// The Mac folders the guest shares (see the agent's mount_data).
const SHARED: [&str; 3] = ["/Users/", "/Volumes/", "/private/"];

struct Stream {
    raw: FSEventStreamRef,
}

unsafe impl Send for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            FSEventStreamStop(self.raw);
            FSEventStreamInvalidate(self.raw);
            FSEventStreamRelease(self.raw); // frees the context via release_ctx
        }
    }
}

pub struct Watcher {
    on_change: Callback,
    state: Mutex<(BTreeSet<String>, Option<Stream>)>,
}

extern "C" fn on_events(_s: FSEventStreamRef, info: *mut c_void, n: usize, paths: *mut c_void, _flags: *const u32, _ids: *const u64) {
    let cb = unsafe { &*(info as *const Callback) };
    let paths = paths as *const *const i8;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let p = unsafe { std::ffi::CStr::from_ptr(*paths.add(i)) };
        out.push(p.to_string_lossy().into_owned());
    }
    cb(out);
}

/// The folders to watch: shared with the guest, none inside another.
fn roots(paths: &BTreeSet<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        let p = p.trim_end_matches('/');
        if !SHARED.iter().any(|s| p.starts_with(s)) {
            continue;
        }
        if out.iter().any(|r| p == r || p.starts_with(&format!("{r}/"))) {
            continue;
        }
        out.retain(|r| !r.starts_with(&format!("{p}/")));
        out.push(p.to_string());
    }
    out
}

impl Watcher {
    pub fn new(on_change: impl Fn(Vec<String>) + Send + Sync + 'static) -> Self {
        Self { on_change: Arc::new(on_change), state: Mutex::new((BTreeSet::new(), None)) }
    }

    /// Watch these bind-mount sources (and nothing else).
    pub fn set(&self, paths: BTreeSet<String>) {
        let mut st = self.state.lock().unwrap();
        if st.0 == paths {
            return;
        }
        st.1 = None; // stop the old stream first
        let roots = roots(&paths);
        st.0 = paths;
        if roots.is_empty() {
            log::info!("file events: off");
            return;
        }
        match self.start(&roots) {
            Some(s) => {
                log::info!("file events: watching {} folder(s)", roots.len());
                st.1 = Some(s);
            }
            None => log::warn!("file events: FSEventStreamCreate failed"),
        }
    }

    fn start(&self, roots: &[String]) -> Option<Stream> {
        unsafe {
            let cstrs: Vec<CString> = roots.iter().filter_map(|r| CString::new(r.as_str()).ok()).collect();
            let strs: Vec<*const c_void> = cstrs.iter().map(|c| CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8)).collect();
            let arr = CFArrayCreate(std::ptr::null(), strs.as_ptr(), strs.len() as isize, &kCFTypeArrayCallBacks as *const c_void);
            for s in &strs {
                CFRelease(*s);
            }
            let ctx_box: *mut Callback = Box::into_raw(Box::new(self.on_change.clone()));
            let ctx = FSEventStreamContext {
                version: 0,
                info: ctx_box as *mut c_void,
                retain: std::ptr::null(),
                release: release_ctx as *const c_void,
                copy_description: std::ptr::null(),
            };
            let raw = FSEventStreamCreate(
                std::ptr::null(),
                on_events,
                &ctx,
                arr,
                SINCE_NOW,
                0.05,
                FLAG_NO_DEFER | FLAG_IGNORE_SELF | FLAG_FILE_EVENTS,
            );
            CFRelease(arr);
            if raw.is_null() {
                drop(Box::from_raw(ctx_box));
                return None;
            }
            let q = dispatch_queue_create(c"cove.fsevents".as_ptr(), std::ptr::null());
            FSEventStreamSetDispatchQueue(raw, q); // the stream retains the queue
            dispatch_release(q);
            if FSEventStreamStart(raw) == 0 {
                FSEventStreamInvalidate(raw);
                FSEventStreamRelease(raw);
                return None;
            }
            Some(Stream { raw })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    #[test]
    fn roots_drop_nested_and_unshared() {
        let s: BTreeSet<String> = ["/Users/a/proj", "/Users/a/proj/src", "/Users/a/other/", "/tmp/x", "/etc", "/private/var/folders/q"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(super::roots(&s), vec!["/Users/a/other", "/Users/a/proj", "/private/var/folders/q"]);
    }

    /// a file written by another process shows up; nothing for the watcher's own writes
    #[test]
    fn sees_other_processes_only() {
        use std::sync::mpsc;
        let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("cove-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let w = super::Watcher::new(move |p| {
            let _ = tx.lock().unwrap().send(p);
        });
        w.set([dir.to_string_lossy().into_owned()].into_iter().collect());
        std::thread::sleep(std::time::Duration::from_millis(300));
        std::fs::write(dir.join("own.txt"), "x").unwrap(); // our own write: ignored
        std::process::Command::new("/bin/sh").arg("-c").arg(format!("echo y > '{}/other.txt'", dir.display())).status().unwrap();
        let mut seen = Vec::new();
        while let Ok(p) = rx.recv_timeout(std::time::Duration::from_secs(2)) {
            seen.extend(p);
        }
        w.set(BTreeSet::new());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(seen.iter().any(|p| p.ends_with("/other.txt")), "{seen:?}");
        assert!(!seen.iter().any(|p| p.ends_with("/own.txt")), "{seen:?}");
    }
}

//! Memory cost of wasmer 7 objects, per unit, for a given wasm file.
//!
//! Answers two questions for the extension's runtime layout:
//! 1. What does one `Engine` + `Store` per instance cost over one shared engine? (≈0.8 KB of heap)
//! 2. What stays behind after an entry is dropped, i.e. on reload of the same file, under each layout?
//!
//! Usage: `memory-benchmark <file.wasm> [count]`

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering::Relaxed};
use wasmer::{Engine, Imports, Instance, Module, Store, Value};

/// Counts the live heap bytes allocated during the current scenario, on any thread (cranelift compiles
/// on rayon workers). Each block carries a header with the scenario it was allocated in, and a free is
/// subtracted only if the block belongs to the current scenario. Freeing or resizing state that predates
/// the baseline (wasmer's globals, earlier scenarios) is therefore not charged, so heap figures are never
/// negative. A block reallocated during the scenario counts in full, as the default `realloc` goes
/// through `alloc` and `dealloc`. The header adds 8+ bytes per block to RSS, not to the heap figures.
struct Counting;
/// The current scenario; 0 before the first, so blocks allocated outside a scenario never count.
static EPOCH: AtomicU64 = AtomicU64::new(0);
static SCOPED: AtomicIsize = AtomicIsize::new(0);

impl Counting {
    /// The inner layout and the header offset: a multiple of the alignment, with room for the tag.
    fn inner(l: Layout) -> (Layout, usize) {
        let align = l.align().max(std::mem::align_of::<u64>());
        (Layout::from_size_align(l.size() + align, align).unwrap(), align)
    }
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let (inner, off) = Self::inner(l);
        let base = System.alloc(inner);
        if base.is_null() {
            return base;
        }
        let p = base.add(off);
        let epoch = EPOCH.load(Relaxed);
        (p as *mut u64).sub(1).write(epoch);
        if epoch != 0 {
            SCOPED.fetch_add(l.size() as isize, Relaxed);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        let (inner, off) = Self::inner(l);
        let epoch = (p as *mut u64).sub(1).read();
        if epoch != 0 && epoch == EPOCH.load(Relaxed) {
            SCOPED.fetch_sub(l.size() as isize, Relaxed);
        }
        System.dealloc(p.sub(off), inner)
    }
}
#[global_allocator]
static A: Counting = Counting;

/// Starts a new scenario: from here on only its own allocations are counted.
fn begin_scope() {
    SCOPED.store(0, Relaxed);
    EPOCH.fetch_add(1, Relaxed);
}

/// `(VmSize, VmRSS)` in KiB, from a single read of `/proc/self/statm` so both come from one snapshot.
fn vm_kb() -> (isize, isize) {
    let page_kb = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as isize / 1024;
    let s = std::fs::read_to_string("/proc/self/statm").expect("Linux /proc is required");
    let mut pages = s.split_whitespace().map(|v| v.parse::<isize>().expect("malformed statm"));
    let (size, resident) = (pages.next().unwrap(), pages.next().unwrap());
    (size * page_kb, resident * page_kb)
}

/// `(VmSize KiB, VmRSS KiB, live heap bytes allocated in this scenario)` at this moment.
fn sample() -> (isize, isize, isize) {
    let heap = SCOPED.load(Relaxed);
    let (vsz, rss) = vm_kb();
    (vsz, rss, heap)
}

/// Return freed pages to the OS so the "after drop" RSS reflects what was really released.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// One scenario's figures: per unit while all units are alive, and what is left after dropping them.
struct Row {
    name: &'static str,
    heap: isize,
    rss: isize,
    vsz: isize,
    retained_heap: isize,
    retained_rss: isize,
}

impl Row {
    fn print(&self) {
        println!(
            "{:<42} per unit: heap {:>9} B   rss {:>6} KiB   vsz {:>9} KiB",
            self.name, self.heap, self.rss, self.vsz
        );
        println!(
            "{:<42} retained after drop: heap {:>9} B   rss {:>6} KiB",
            "", self.retained_heap, self.retained_rss
        );
    }
}

/// Measures without printing, so that formatting and stdout do not allocate between scenarios.
fn measure<T>(name: &'static str, n: usize, mut f: impl FnMut() -> T) -> Row {
    // Release whatever the warm-up, earlier scenarios or this scenario's setup freed, so the baseline
    // does not include free pages that the trim below would otherwise charge to this scenario as negative.
    trim();
    begin_scope();
    let (v0, r0, h0) = sample();
    let mut keep = Vec::with_capacity(n);
    for _ in 0..n {
        keep.push(f());
    }
    let (v1, r1, h1) = sample();
    drop(keep);
    trim();
    let (_, r2, h2) = sample();
    let n = n as isize;
    Row {
        name,
        heap: (h1 - h0) / n,
        rss: (r1 - r0) / n,
        vsz: (v1 - v0) / n,
        retained_heap: h2 - h0,
        retained_rss: r2 - r0,
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args.next().unwrap_or_else(|| {
        eprintln!("usage: memory-benchmark <file.wasm> [count]");
        std::process::exit(2)
    });
    let n: usize = args.next().map(|s| s.parse().expect("count")).unwrap_or(50);
    let bytes = std::fs::read(&path).expect("cannot read wasm file");
    let wasm: &[u8] = &bytes;
    println!("module {path}: {} bytes, {n} units per scenario\n", bytes.len());

    // Warm up wasmer's lazily initialised global state so it is not charged to the first scenario.
    {
        let e = Engine::default();
        let m = Module::new(&e, wasm).expect("compile");
        let mut s = Store::new(e.clone());
        Instance::new(&mut s, &m, &Imports::new()).expect("instantiate");
    }

    // Allocated before the first scenario, so pushing results never reallocates inside one.
    let mut rows = Vec::with_capacity(16);

    rows.push(measure("Engine::default()", n, Engine::default));

    let e = Engine::default();
    rows.push(measure("Store::new (shared engine)", n, || Store::new(e.clone())));

    let e = Engine::default();
    rows.push(measure("Module::new (compile, shared engine)", n, || Module::new(&e, wasm).unwrap()));

    let e = Engine::default();
    let m = Module::new(&e, wasm).unwrap();
    let mut s = Store::new(e.clone());
    rows.push(measure("Instance only (shared engine+module+store)", n, || {
        Instance::new(&mut s, &m, &Imports::new()).unwrap()
    }));
    drop(s);

    let e = Engine::default();
    let m = Module::new(&e, wasm).unwrap();
    rows.push(measure("Store+Instance (shared engine+module)", n, || {
        let mut s = Store::new(e.clone());
        let i = Instance::new(&mut s, &m, &Imports::new()).unwrap();
        (s, i)
    }));

    let e = Engine::default();
    rows.push(measure("Module+Store+Instance (shared engine)", n, || {
        let m = Module::new(&e, wasm).unwrap();
        let mut s = Store::new(e.clone());
        let i = Instance::new(&mut s, &m, &Imports::new()).unwrap();
        (m, s, i)
    }));

    rows.push(measure("Engine+Module+Store+Instance (extension)", n, || {
        let e = Engine::default();
        let m = Module::new(&e, wasm).unwrap();
        let mut s = Store::new(e.clone());
        let i = Instance::new(&mut s, &m, &Imports::new()).unwrap();
        (e, m, s, i)
    }));

    // Same, plus one call that touches 4 pages of linear memory if the module exports `touch(i32)`.
    rows.push(measure("extension layout + call touch(4 pages)", n, || {
        let e = Engine::default();
        let m = Module::new(&e, wasm).unwrap();
        let mut s = Store::new(e.clone());
        let i = Instance::new(&mut s, &m, &Imports::new()).unwrap();
        if let Ok(f) = i.exports.get_function("touch") {
            f.call(&mut s, &[Value::I32(4)]).unwrap();
        }
        (e, m, s, i)
    }));

    for row in &rows {
        row.print();
    }
}

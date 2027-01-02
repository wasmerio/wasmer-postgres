//! How long a backend would take to load a module on the first call to one of its functions:
//! compiling the wasm bytes (what the extension does) against deserializing the bytes of
//! `Module::serialize` (what a cache of compiled modules would do). Instantiation, the same in both
//! cases, is timed separately.
//!
//! Compiles the way the extension's `runtime::compile` does: Cranelift on one thread, with rayon's
//! global pool reduced to the calling thread. Each load uses a new `Engine`, as each instance does
//! in the extension.
//!
//! Usage: `compile-vs-deserialize <file.wasm> [runs]`

use std::{
    num::NonZero,
    time::{Duration, Instant},
};
use wasmer::{sys::Cranelift, Engine, Imports, Instance, Module, Store, Type, Value};

fn engine() -> Engine {
    let mut cranelift = Cranelift::new();
    cranelift.num_threads(NonZero::<usize>::MIN);
    cranelift.into()
}

/// (min, median, max) in milliseconds.
fn stats(mut times: Vec<Duration>) -> (f64, f64, f64) {
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    (
        ms(times[0]),
        ms(times[times.len() / 2]),
        ms(times[times.len() - 1]),
    )
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: compile-vs-deserialize <file.wasm> [runs]");
    let runs: usize = args
        .next()
        .map_or(5, |r| r.parse().expect("runs is a number"));
    rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .use_current_thread()
        .build_global()
        .expect("rayon's global pool is configured once, here");
    let bytes = std::fs::read(&path).expect("readable wasm file");

    let mut compile = Vec::with_capacity(runs);
    let mut artifact = None;
    for _ in 0..runs {
        let engine = engine();
        let start = Instant::now();
        let module = Module::new(&engine, &bytes).expect("module compiles");
        compile.push(start.elapsed());
        artifact.get_or_insert_with(|| module.serialize().expect("module serializes"));
    }
    let artifact = artifact.expect("at least one run");

    let mut deserialize = Vec::with_capacity(runs);
    let mut instantiate = Vec::with_capacity(runs);
    for _ in 0..runs {
        let engine = engine();
        let start = Instant::now();
        // The copy stands for reading the bytes out of a table into an owned, aligned buffer.
        let owned = artifact.to_vec();
        // SAFETY: the bytes were produced by `Module::serialize` above, in this process.
        let module = unsafe { Module::deserialize(&engine, owned) }.expect("module deserializes");
        deserialize.push(start.elapsed());
        let mut store = Store::new(engine);
        let start = Instant::now();
        Instance::new(&mut store, &module, &Imports::new()).expect("module instantiates");
        instantiate.push(start.elapsed());
    }

    // The deserialized module must behave like the compiled one: call every export that takes
    // and returns i32s, with the same arguments, on an instance of each.
    let results = |module: &Module, engine: Engine| {
        let mut store = Store::new(engine);
        let instance = Instance::new(&mut store, module, &Imports::new()).expect("instantiates");
        let mut results = Vec::new();
        for (name, export) in instance.exports.iter() {
            let wasmer::Extern::Function(function) = export else {
                continue;
            };
            let ty = function.ty(&store);
            if ty
                .params()
                .iter()
                .chain(ty.results())
                .any(|t| *t != Type::I32)
            {
                continue;
            }
            if ["touch", "alloc"].contains(&name.as_str()) {
                continue; // touch writes all of memory, alloc moves a bump pointer
            }
            let args: Vec<Value> = (0..ty.params().len())
                .map(|i| Value::I32(i as i32 + 7))
                .collect();
            let out = function
                .call(&mut store, &args)
                .map(|r| r.to_vec())
                .map_err(|e| e.message());
            results.push((name.clone(), format!("{out:?}")));
        }
        results
    };
    let compiled_engine = engine();
    let compiled = Module::new(&compiled_engine, &bytes).expect("module compiles");
    let deserialized_engine = engine();
    // SAFETY: as above.
    let deserialized = unsafe { Module::deserialize(&deserialized_engine, artifact.to_vec()) }
        .expect("deserializes");
    let expected = results(&compiled, compiled_engine);
    assert_eq!(expected, results(&deserialized, deserialized_engine));

    let (c_min, c_med, c_max) = stats(compile);
    let (d_min, d_med, d_max) = stats(deserialize);
    let (i_min, i_med, i_max) = stats(instantiate);
    println!(
        "{path}: wasm {} KiB, serialized {} KiB, {runs} runs",
        bytes.len() / 1024,
        artifact.len() / 1024
    );
    println!("  compile      min {c_min:9.2} ms  median {c_med:9.2} ms  max {c_max:9.2} ms");
    println!("  deserialize  min {d_min:9.2} ms  median {d_med:9.2} ms  max {d_max:9.2} ms");
    println!("  instantiate  min {i_min:9.2} ms  median {i_med:9.2} ms  max {i_max:9.2} ms");
    println!("  compile / deserialize (medians): {:.0}x", c_med / d_med);
    println!(
        "  same results from {} exports, compiled and deserialized",
        expected.len()
    );
}

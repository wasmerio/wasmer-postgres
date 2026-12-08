use std::{cell::RefCell, collections::BTreeMap, num::NonZero, sync::Once};

use pgrx::prelude::*; // error!, warning!
use uuid::Uuid;
use wasmer::{
    CompileError, Engine, ExternType, Imports, Instance, Module, Store, Type, Value, sys::Cranelift,
};

pub struct InstanceInfo {
    #[allow(dead_code)] // never read; held only so the compiled code lives as long as the entry
    pub engine: Engine, // one per instance: owns the compiled code
    pub store: Store, // one per instance: owns the VM instance and its linear memory
    pub module: Module,
    pub instance: Instance,
    pub wasm_file: String,
}
// Dropping an InstanceInfo frees everything: code, memory (munmap) and VM instance.

pub struct Runtime {
    pub instances: BTreeMap<String, InstanceInfo>,
}

thread_local! {
    static RUNTIME: RefCell<Runtime> = const { RefCell::new(Runtime { instances: BTreeMap::new() }) };
}

/// Runs `f` with the backend's instance map borrowed.
///
/// Inside `f` do only map operations, the wasm call and `error!`. The borrow is released by Rust
/// unwinding, which `error!` does. Anything that could leave by a Postgres `siglongjmp` instead
/// would leave the map borrowed for the rest of the backend, so no logging, no SPI and no interrupt
/// checks in here, and nothing fallible that does not need the map.
pub fn with_runtime<R>(f: impl FnOnce(&mut Runtime) -> R) -> R {
    RUNTIME.with(|r| f(&mut r.borrow_mut()))
}

/// Blocks every asynchronous signal on the calling thread until dropped. A thread spawned
/// meanwhile inherits the full mask, so no Postgres signal handler can ever run on it.
/// The four synchronous fault signals stay deliverable: wasmer and Postgres both need them.
struct AsyncSignalsBlocked(libc::sigset_t);

impl AsyncSignalsBlocked {
    fn new() -> Self {
        // SAFETY: plain libc calls on zero-initialised sigsets that live on this stack frame.
        unsafe {
            let mut all: libc::sigset_t = std::mem::zeroed();
            libc::sigfillset(&mut all);
            for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGFPE, libc::SIGILL] {
                libc::sigdelset(&mut all, signal);
            }
            let mut previous: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, &all, &mut previous);
            Self(previous)
        }
    }
}

impl Drop for AsyncSignalsBlocked {
    fn drop(&mut self) {
        // SAFETY: restores the mask saved by `new` on the same thread.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
    }
}

/// Compiles `bytes` without leaving a thread behind in the backend. This is the only place that
/// may compile a module.
///
/// A Postgres backend is single-threaded and its signal handlers assume so. With its defaults
/// wasmer compiles on a rayon pool of one thread per core and runs part of the work on rayon's
/// global pool, whose workers never exit: every backend that loaded a module would keep them, and
/// a signal sent to the process could run a Postgres handler on one of them.
fn compile(bytes: &[u8]) -> Result<(Engine, Module), CompileError> {
    static RAYON: Once = Once::new();
    // The backend thread becomes rayon's whole global pool, so the `par_iter`s wasmer runs on
    // it execute inline and no worker is ever spawned. This rayon is the copy linked into this
    // `.so`; nothing else can have initialised it.
    RAYON.call_once(|| {
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .use_current_thread()
            .build_global()
            .expect("rayon's global pool is initialised here and nowhere else");
    });
    let mut cranelift = Cranelift::new();
    cranelift.num_threads(NonZero::<usize>::MIN); // 1 instead of available_parallelism()
    let engine: Engine = cranelift.into();
    // wasmer still builds its own one-thread pool per compile; it must not see Postgres signals.
    let _blocked = AsyncSignalsBlocked::new();
    let module = Module::new(&engine, bytes)?;
    Ok((engine, module))
}

/// Everything that can fail happens here, outside the RefCell borrow.
fn load(wasm_file: &str) -> Result<(String, InstanceInfo), String> {
    let bytes = std::fs::read(wasm_file).map_err(|e| format!("cannot read `{wasm_file}`: {e}"))?;
    let (engine, module) =
        compile(&bytes).map_err(|e| format!("cannot compile `{wasm_file}`: {e}"))?;
    // The first `Store` installs wasmer's signal handlers, once per process. That must never
    // happen in the postmaster: every backend installs its own SIGFPE handler over the inherited
    // one, while wasmer's once-per-process guard would say its handler is still in place.
    debug_assert!(unsafe { pg_sys::MyProcPid != pg_sys::PostmasterPid });
    let mut store = Store::new(engine.clone());
    let instance = Instance::new(&mut store, &module, &Imports::new())
        .map_err(|e| format!("cannot instantiate `{wasm_file}`: {e}"))?;
    let id = Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        blake3::hash(&bytes).to_hex().as_bytes(),
    )
    .hyphenated()
    .to_string();
    Ok((
        id,
        InstanceInfo {
            engine,
            store,
            module,
            instance,
            wasm_file: wasm_file.to_owned(),
        },
    ))
}

/// Parity: NULL on any failure, never an ERROR. Same hash ⇒ same id ⇒ the entry is replaced and the
/// old InstanceInfo (code, memory, VM instance) is dropped, after the borrow is released.
pub fn new_instance(wasm_file: &str) -> Option<String> {
    match load(wasm_file) {
        Ok((id, info)) => {
            let replaced = with_runtime(|rt| rt.instances.insert(id.clone(), info));
            drop(replaced);
            Some(id)
        }
        Err(msg) => {
            warning!("wasmer._new_instance: {msg}"); // deliberately outside with_runtime
            None
        }
    }
}

/// Messages are the 0.1.0 ones verbatim.
pub fn invoke_function(instance_id: &str, function_name: &str, arguments: &[i64]) -> Option<i64> {
    with_runtime(|rt| {
        let Some(info) = rt.instances.get_mut(instance_id) else {
            error!("Instance with ID `{instance_id}` isn't found.");
        };
        let function = match info.instance.exports.get_function(function_name) {
            Ok(f) => f,
            Err(e) => error!(
                "Exported function `{function_name}` does not exist in instance `{instance_id}`: {e}"
            ),
        };
        let ty = function.ty(&info.store);
        let params = ty.params();
        if params.len() != arguments.len() {
            error!(
                "Failed to call the `{function_name}` exported function of instance `{instance_id}`: Invalid number of arguments."
            );
        }
        let mut values = Vec::with_capacity(params.len());
        for (param, arg) in params.iter().zip(arguments) {
            values.push(match param {
                Type::I32 => Value::I32(*arg as i32),
                Type::I64 => Value::I64(*arg),
                _ => error!(
                    "Failed to call the `{function_name}` exported function of instance `{instance_id}`: Cannot call it because one of its argument expect a float (`f32` or `f64`), and it is not supported yet by the Postgres extension."
                ),
            });
        }
        // `RuntimeError`'s Display appends a multi-line wasm backtrace; `message()` is just the trap
        // text ("unreachable", "out of bounds memory access"), which is what belongs in an ERROR.
        let results = match function.call(&mut info.store, &values) {
            Ok(r) => r,
            Err(e) => error!(
                "Failed to call the `{function_name}` exported function of instance `{instance_id}`: {}",
                e.message()
            ),
        };
        match &*results {
            [Value::I32(v)] => Some(*v as i64),
            [Value::I64(v)] => Some(*v),
            _ => None,
        }
    })
}

pub fn wasm_type_to_pg_type(ty: &Type) -> &'static str {
    match ty {
        Type::I32 => "int4",
        Type::I64 => "int8",
        Type::F32 | Type::F64 => "numeric",
        Type::V128 | Type::ExternRef | Type::FuncRef | Type::ExceptionRef => "decimal", // 0.1.0 catch-all arm
    }
}

/// (id, wasm_file) in id order.
pub fn instances() -> Vec<(String, String)> {
    with_runtime(|rt| {
        rt.instances
            .iter()
            .map(|(id, i)| (id.clone(), i.wasm_file.clone()))
            .collect()
    })
}

/// (instance_id, name, inputs, outputs): instances in id order, exports in bytecode order.
pub fn exported_functions() -> Vec<(String, String, String, String)> {
    with_runtime(|rt| {
        rt.instances
            .iter()
            .flat_map(|(id, info)| {
                info.module
                    .exports()
                    .filter_map(move |export| match export.ty() {
                        ExternType::Function(ft) => Some((
                            id.clone(),
                            export.name().to_owned(),
                            ft.params()
                                .iter()
                                .map(wasm_type_to_pg_type)
                                .collect::<Vec<_>>()
                                .join(","),
                            ft.results()
                                .iter()
                                .map(wasm_type_to_pg_type)
                                .collect::<Vec<_>>()
                                .join(","),
                        )),
                        _ => None,
                    })
            })
            .collect()
    })
}

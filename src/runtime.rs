use std::{cell::RefCell, collections::BTreeMap, num::NonZero, sync::Once};

use pgrx::prelude::*; // error!, ereport!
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
}
// Dropping an InstanceInfo frees everything: code, memory (munmap) and VM instance.

pub struct Runtime {
    pub instances: BTreeMap<Uuid, InstanceInfo>,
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

/// The id of the instance of a module: a UUIDv5 of the BLAKE3 hash of its bytes, so the same bytes
/// always give the same id, in every backend.
pub fn instance_id(bytes: &[u8]) -> Uuid {
    Uuid::new_v5(
        &Uuid::NAMESPACE_OID,
        blake3::hash(bytes).to_hex().as_bytes(),
    )
}

/// Everything that can fail happens here, outside the RefCell borrow.
fn load(bytes: &[u8]) -> Result<InstanceInfo, (PgSqlErrorCode, String)> {
    let (engine, module) = compile(bytes).map_err(|e| {
        (
            PgSqlErrorCode::ERRCODE_INVALID_BINARY_REPRESENTATION,
            format!("cannot compile the module: {e}"),
        )
    })?;
    // The first `Store` installs wasmer's signal handlers, once per process. That must never
    // happen in the postmaster: every backend installs its own SIGFPE handler over the inherited
    // one, while wasmer's once-per-process guard would say its handler is still in place.
    debug_assert!(unsafe { pg_sys::MyProcPid != pg_sys::PostmasterPid });
    let mut store = Store::new(engine.clone());
    let instance = Instance::new(&mut store, &module, &Imports::new()).map_err(|e| {
        (
            PgSqlErrorCode::ERRCODE_EXTERNAL_ROUTINE_EXCEPTION,
            format!("cannot instantiate the module: {e}"),
        )
    })?;
    Ok(InstanceInfo {
        engine,
        store,
        module,
        instance,
    })
}

/// Loads `bytes` as the instance `id` of this backend, or raises an ERROR whose message starts
/// with `prefix`: an invalid module is `invalid_binary_representation`, one that fails to
/// instantiate (imports, a trap in its start function) is `external_routine_exception`. An
/// instance already loaded under `id` is replaced, and the old InstanceInfo (code, memory, VM
/// instance) is dropped after the borrow is released.
fn load_as(id: Uuid, bytes: &[u8], prefix: &str) {
    match load(bytes) {
        Ok(info) => {
            let replaced = with_runtime(|rt| rt.instances.insert(id, info));
            drop(replaced);
        }
        // outside with_runtime, like every ERROR that does not need the map
        Err((code, msg)) => {
            ereport!(ERROR, code, format!("{prefix}{msg}"));
        }
    }
}

/// Loads a module and returns its instance id (see `load_as` for the errors).
pub fn new_instance(bytes: &[u8]) -> Uuid {
    let id = instance_id(bytes);
    load_as(id, bytes, "wasmer.new_instance: ");
    id
}

/// Loads, in this backend, the module that another backend (or an earlier session) registered
/// under `id`. The caller has checked that `id` is the id of `bytes`.
pub fn load_registered(id: Uuid, bytes: &[u8]) {
    debug_assert_eq!(id, instance_id(bytes));
    load_as(id, bytes, &format!("Cannot load instance `{id}`: "));
}

/// Whether this backend has loaded the instance `id`.
pub fn is_loaded(id: Uuid) -> bool {
    with_runtime(|rt| rt.instances.contains_key(&id))
}

/// Unloads the instance `id` from this backend, freeing its code, memory and VM instance. Returns
/// whether it was loaded. The InstanceInfo is dropped after the borrow is released.
pub fn drop_instance(id: Uuid) -> bool {
    let removed = with_runtime(|rt| rt.instances.remove(&id));
    removed.is_some()
}

/// Unloads every instance, as if the backend had just started. Test helper.
#[cfg(any(test, feature = "pg_test"))]
pub fn forget_instances() {
    let forgotten = with_runtime(|rt| std::mem::take(&mut rt.instances));
    drop(forgotten);
}

/// Calls an export and returns its results, all of them `i32` or `i64`, exactly `expected_count`
/// of them unless it is `None`: both are checked against the export's type before the call.
/// Messages are the 0.1.0 ones verbatim, except for the type checks, which name the type that is
/// not supported (0.1.0 called every one of them a float), and the result checks, which 0.1.0 did
/// not have.
fn call(
    instance_id: Uuid,
    function_name: &str,
    arguments: &[i64],
    expected_count: Option<usize>,
) -> Vec<i64> {
    with_runtime(|rt| {
        let Some(info) = rt.instances.get_mut(&instance_id) else {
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
                other => error!(
                    "Failed to call the `{function_name}` exported function of instance `{instance_id}`: Cannot call it because one of its parameters has type `{}`, which is not supported yet by the Postgres extension.",
                    wasm_type_name(other)
                ),
            });
        }
        let result_count = ty.results().len();
        if let Some(expected) = expected_count
            && expected != result_count
        {
            error!(
                "Failed to call the `{function_name}` exported function of instance `{instance_id}`: It returns {result_count} values, expected {expected}."
            );
        }
        if let Some(other) = ty
            .results()
            .iter()
            .find(|r| !matches!(r, Type::I32 | Type::I64))
        {
            error!(
                "Failed to call the `{function_name}` exported function of instance `{instance_id}`: Cannot call it because one of its results has type `{}`, which is not supported yet by the Postgres extension.",
                wasm_type_name(other)
            );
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
        results
            .iter()
            .map(|v| match v {
                Value::I32(v) => i64::from(*v),
                Value::I64(v) => *v,
                _ => unreachable!("result types are checked before the call"),
            })
            .collect()
    })
}

/// For an export that returns nothing.
pub fn invoke_function_noret(instance_id: Uuid, function_name: &str, arguments: &[i64]) {
    call(instance_id, function_name, arguments, Some(0));
}

/// For an export that returns exactly one `i32` or `i64`.
pub fn invoke_function_oneret(instance_id: Uuid, function_name: &str, arguments: &[i64]) -> i64 {
    call(instance_id, function_name, arguments, Some(1))[0]
}

/// For an export that returns any number of `i32` or `i64`, all of them in order.
pub fn invoke_function_multiret(
    instance_id: Uuid,
    function_name: &str,
    arguments: &[i64],
) -> Vec<i64> {
    call(instance_id, function_name, arguments, None)
}

/// The type as written in the WebAssembly text format.
fn wasm_type_name(ty: &Type) -> &'static str {
    match ty {
        Type::I32 => "i32",
        Type::I64 => "i64",
        Type::F32 => "f32",
        Type::F64 => "f64",
        Type::V128 => "v128",
        Type::ExternRef => "externref",
        Type::FuncRef => "funcref",
        Type::ExceptionRef => "exnref",
    }
}

/// The SQL type a wasm value of type `ty` is passed as, or `None` if there is none yet: the export
/// is then listed but gets no SQL function.
fn wasm_type_to_pg_type(ty: &Type) -> Option<&'static str> {
    match ty {
        Type::I32 => Some("int4"),
        Type::I64 => Some("int8"),
        Type::F32
        | Type::F64
        | Type::V128
        | Type::ExternRef
        | Type::FuncRef
        | Type::ExceptionRef => None,
    }
}

/// Instance ids in id order.
pub fn instances() -> Vec<Uuid> {
    with_runtime(|rt| rt.instances.keys().copied().collect())
}

/// SQL types, one per parameter or result, `None` where there is none.
type SqlTypes = Vec<Option<String>>;

/// (instance_id, name, inputs, outputs): instances in id order, exports in bytecode order.
pub fn exported_functions() -> Vec<(Uuid, String, SqlTypes, SqlTypes)> {
    with_runtime(|rt| {
        rt.instances
            .iter()
            .flat_map(|(id, info)| {
                info.module
                    .exports()
                    .filter_map(move |export| match export.ty() {
                        ExternType::Function(ft) => Some((
                            *id,
                            export.name().to_owned(),
                            ft.params()
                                .iter()
                                .map(|ty| wasm_type_to_pg_type(ty).map(str::to_owned))
                                .collect(),
                            ft.results()
                                .iter()
                                .map(|ty| wasm_type_to_pg_type(ty).map(str::to_owned))
                                .collect(),
                        )),
                        _ => None,
                    })
            })
            .collect()
    })
}

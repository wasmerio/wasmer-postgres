use pgrx::prelude::*;

use crate::runtime;

#[pg_extern(name = "wasmer__new_instance")]
fn new_instance(wasm_file: &str) -> Option<String> {
    runtime::new_instance(wasm_file)
}

/// SQL: wasmer__invoke_function(text, text, VARIADIC bigint[]) RETURNS bigint STRICT
#[pg_extern(name = "wasmer__invoke_function")]
fn invoke_function(
    instance_id: &str,
    function_name: &str,
    arguments: VariadicArray<'_, i64>,
) -> Option<i64> {
    let mut args = Vec::with_capacity(arguments.len());
    for a in arguments.iter() {
        args.push(a?); // NULL element ⇒ NULL, mirrors the old STRICT functions; STRICT only sees the array datum
    }
    runtime::invoke_function(instance_id, function_name, &args)
}

#[pg_extern(name = "wasmer__instances")]
fn instances() -> TableIterator<'static, (name!(id, String), name!(wasm_file, String))> {
    TableIterator::new(runtime::instances())
}

#[pg_extern(name = "wasmer__exported_functions")]
fn exported_functions() -> TableIterator<
    'static,
    (
        name!(instance_id, String),
        name!(name, String),
        name!(inputs, String),
        name!(outputs, String),
    ),
> {
    TableIterator::new(runtime::exported_functions())
}

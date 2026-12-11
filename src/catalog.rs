use pgrx::prelude::*;

use crate::runtime;

#[pg_extern(name = "_new_instance")]
fn new_instance(module: &[u8]) -> String {
    runtime::new_instance(module)
}

/// The arguments, or `None` if one of them is NULL: the `_invoke_function_*` functions are STRICT,
/// but STRICT only sees the array datum, not its elements.
fn arguments(arguments: Array<'_, i64>) -> Option<Vec<i64>> {
    arguments.iter().collect()
}

/// SQL: wasmer._invoke_function_noret(text, text, bigint[]) RETURNS void STRICT
#[pg_extern(name = "_invoke_function_noret")]
fn invoke_function_noret(instance_id: &str, function_name: &str, arguments: Array<'_, i64>) {
    if let Some(args) = self::arguments(arguments) {
        runtime::invoke_function_noret(instance_id, function_name, &args);
    }
}

/// SQL: wasmer._invoke_function_oneret(text, text, bigint[]) RETURNS bigint STRICT
#[pg_extern(name = "_invoke_function_oneret")]
fn invoke_function_oneret(
    instance_id: &str,
    function_name: &str,
    arguments: Array<'_, i64>,
) -> Option<i64> {
    let args = self::arguments(arguments)?;
    Some(runtime::invoke_function_oneret(
        instance_id,
        function_name,
        &args,
    ))
}

/// SQL: wasmer._invoke_function_multiret(text, text, bigint[]) RETURNS bigint[] STRICT
#[pg_extern(name = "_invoke_function_multiret")]
fn invoke_function_multiret(
    instance_id: &str,
    function_name: &str,
    arguments: Array<'_, i64>,
) -> Option<Vec<i64>> {
    let args = self::arguments(arguments)?;
    Some(runtime::invoke_function_multiret(
        instance_id,
        function_name,
        &args,
    ))
}

#[pg_extern(name = "_instances")]
fn instances() -> TableIterator<'static, (name!(id, String),)> {
    TableIterator::new(runtime::instances().into_iter().map(|id| (id,)))
}

#[pg_extern(name = "_exported_functions")]
#[allow(clippy::type_complexity)] // the view's columns, spelled out for pgrx to map to SQL
fn exported_functions() -> TableIterator<
    'static,
    (
        name!(instance_id, String),
        name!(name, String),
        name!(inputs, Vec<Option<String>>),
        name!(outputs, Vec<Option<String>>),
    ),
> {
    TableIterator::new(runtime::exported_functions())
}

use pgrx::prelude::*;

use crate::{modules, runtime};

/// The extension keeps ids as `uuid::Uuid`; SQL sees them as `uuid`.
pub(crate) fn to_sql(id: uuid::Uuid) -> pgrx::Uuid {
    pgrx::Uuid::from_bytes(id.into_bytes())
}

fn from_sql(id: pgrx::Uuid) -> uuid::Uuid {
    uuid::Uuid::from_bytes(*id)
}

/// Loads `module` in this backend and registers it for every other one.
#[pg_extern(name = "_new_instance")]
fn new_instance(module: &[u8]) -> pgrx::Uuid {
    let id = runtime::new_instance(module);
    modules::register(id, module);
    to_sql(id)
}

/// Unregisters module `id`, once `wasmer.remove_module` has dropped its generated functions, and
/// returns whether it was registered. Refuses while any of them remains, as when called directly.
#[pg_extern(name = "_remove_module")]
fn remove_module(id: pgrx::Uuid) -> bool {
    modules::unregister(from_sql(id))
}

/// The arguments, or `None` if one of them is NULL: the `_invoke_function_*` functions are STRICT,
/// but STRICT only sees the array datum, not its elements.
fn arguments(arguments: Array<'_, i64>) -> Option<Vec<i64>> {
    arguments.iter().collect()
}

/// SQL: wasmer._invoke_function_noret(uuid, text, bigint[]) RETURNS void STRICT
#[pg_extern(name = "_invoke_function_noret")]
fn invoke_function_noret(instance_id: pgrx::Uuid, function_name: &str, arguments: Array<'_, i64>) {
    if let Some(args) = self::arguments(arguments) {
        let id = from_sql(instance_id);
        modules::ensure_loaded(id);
        runtime::invoke_function_noret(id, function_name, &args);
    }
}

/// SQL: wasmer._invoke_function_oneret(uuid, text, bigint[]) RETURNS bigint STRICT
#[pg_extern(name = "_invoke_function_oneret")]
fn invoke_function_oneret(
    instance_id: pgrx::Uuid,
    function_name: &str,
    arguments: Array<'_, i64>,
) -> Option<i64> {
    let args = self::arguments(arguments)?;
    let id = from_sql(instance_id);
    modules::ensure_loaded(id);
    Some(runtime::invoke_function_oneret(id, function_name, &args))
}

/// SQL: wasmer._invoke_function_multiret(uuid, text, bigint[]) RETURNS bigint[] STRICT
#[pg_extern(name = "_invoke_function_multiret")]
fn invoke_function_multiret(
    instance_id: pgrx::Uuid,
    function_name: &str,
    arguments: Array<'_, i64>,
) -> Option<Vec<i64>> {
    let args = self::arguments(arguments)?;
    let id = from_sql(instance_id);
    modules::ensure_loaded(id);
    Some(runtime::invoke_function_multiret(id, function_name, &args))
}

#[pg_extern(name = "_instances")]
fn instances() -> TableIterator<'static, (name!(id, pgrx::Uuid),)> {
    TableIterator::new(runtime::instances().into_iter().map(|id| (to_sql(id),)))
}

#[pg_extern(name = "_exported_functions")]
#[allow(clippy::type_complexity)] // the view's columns, spelled out for pgrx to map to SQL
fn exported_functions() -> TableIterator<
    'static,
    (
        name!(instance_id, pgrx::Uuid),
        name!(name, String),
        name!(inputs, Vec<Option<String>>),
        name!(outputs, Vec<Option<String>>),
    ),
> {
    TableIterator::new(
        runtime::exported_functions()
            .into_iter()
            .map(|(id, name, inputs, outputs)| (to_sql(id), name, inputs, outputs)),
    )
}

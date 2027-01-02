//! The modules registered with `wasmer.new_instance`, kept in table `wasmer._modules` so that every
//! backend can load them on the first call to one of their functions.
//!
//! The table grants nothing to anyone: its rows are read and written only here, as the table's
//! owner (the role that created the extension). That keeps it consistent with the instance ids and
//! the generated functions: no user can change the bytes behind an id, or remove a module whose
//! functions are still there. A user sees the metadata through the view `wasmer.modules`.
//!
//! Nothing here may run inside `runtime::with_runtime`: SPI can raise an ERROR.

use pgrx::function_name;
use pgrx::pg_sys::panic::ErrorReport;
use pgrx::prelude::*;
use uuid::Uuid;

use crate::{catalog::to_sql, runtime};

/// Runs as the owner of `wasmer._modules` until dropped, then as before.
///
/// Like Postgres's own `SECURITY DEFINER` handling, with `SECURITY_RESTRICTED_OPERATION`. The
/// queries run with the caller's `search_path` and the owner's rights, so they qualify every
/// name, operators included. Dropping restores the user on Rust unwinding too; an ERROR that
/// aborts the (sub)transaction restores it in Postgres as well.
struct AsTableOwner {
    user: pg_sys::Oid,
    context: i32,
}

impl AsTableOwner {
    fn new() -> Self {
        let owner = Spi::get_one::<pg_sys::Oid>(
            "SELECT relowner FROM pg_catalog.pg_class \
             WHERE oid OPERATOR(pg_catalog.=) 'wasmer._modules'::pg_catalog.regclass",
        )
        .unwrap_or_else(|e| error!("cannot find the owner of wasmer._modules: {e}"))
        .unwrap_or_else(|| error!("cannot find the owner of wasmer._modules"));
        let mut user = pg_sys::InvalidOid;
        let mut context = 0;
        // SAFETY: plain reads and writes of the backend's current user and security context.
        unsafe {
            pg_sys::GetUserIdAndSecContext(&mut user, &mut context);
            pg_sys::SetUserIdAndSecContext(
                owner,
                context
                    | (pg_sys::SECURITY_LOCAL_USERID_CHANGE | pg_sys::SECURITY_RESTRICTED_OPERATION)
                        as i32,
            );
        }
        Self { user, context }
    }
}

impl Drop for AsTableOwner {
    fn drop(&mut self) {
        // SAFETY: restores what `new` saved.
        unsafe { pg_sys::SetUserIdAndSecContext(self.user, self.context) };
    }
}

/// Records `module`, whose instance id is `id`. Loading the same module again keeps the row.
pub fn register(id: Uuid, module: &[u8]) {
    let _as_owner = AsTableOwner::new();
    Spi::run_with_args(
        "INSERT INTO wasmer._modules (id, module) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING",
        &[to_sql(id).into(), module.into()],
    )
    .unwrap_or_else(|e| error!("cannot register the module of instance `{id}`: {e}"));
}

/// Whether a function, not a procedure, is still tagged with `SET wasmer.module = '<id>'`: the ones
/// `wasmer.remove_module` drops. Runs with the caller's rights, which can read `pg_proc`, so every
/// name is qualified: a hostile `search_path` must not make it say no.
fn tagged_functions_remain(id: Uuid) -> bool {
    Spi::get_one_with_args::<bool>(
        "SELECT EXISTS (SELECT FROM pg_catalog.pg_proc \
         WHERE prokind OPERATOR(pg_catalog.=) 'f' \
           AND $1 OPERATOR(pg_catalog.=) ANY (proconfig))",
        &[format!("wasmer.module={id}").into()],
    )
    .unwrap_or_else(|e| error!("cannot look for the functions of instance `{id}`: {e}"))
    .unwrap_or_else(|| error!("cannot look for the functions of instance `{id}`"))
}

/// Unregisters the module `id` and unloads it from this backend; returns whether it was
/// registered. Other backends keep their instance until they exit, but cannot load it again.
///
/// The generated functions are left to the caller, which drops them with its own rights first.
/// While one of them remains this is an ERROR, whoever calls it: the function would outlive its
/// module, and fail in every connection that has not loaded it yet, and after a restore.
pub fn unregister(id: Uuid) -> bool {
    if tagged_functions_remain(id) {
        ErrorReport::new(
            PgSqlErrorCode::ERRCODE_DEPENDENT_OBJECTS_STILL_EXIST,
            format!(
                "cannot unregister the module of instance `{id}`: functions tagged with it remain"
            ),
            function_name!(),
        )
        .set_hint("Call wasmer.remove_module, which drops them first.")
        .report(PgLogLevel::ERROR);
        unreachable!("an ERROR does not return");
    }
    let removed = {
        let _as_owner = AsTableOwner::new();
        Spi::connect_mut(|client| {
            client
                .update(
                    "DELETE FROM wasmer._modules WHERE id OPERATOR(pg_catalog.=) $1",
                    None,
                    &[to_sql(id).into()],
                )
                .map(|deleted| !deleted.is_empty())
        })
        .unwrap_or_else(|e| error!("cannot unregister the module of instance `{id}`: {e}"))
    };
    runtime::drop_instance(id);
    removed
}

/// The bytes of the module registered under `id`, if any.
fn registered_module(id: Uuid) -> Option<Vec<u8>> {
    let _as_owner = AsTableOwner::new();
    // A scalar subquery: one row, NULL when there is no module.
    Spi::get_one_with_args::<Vec<u8>>(
        "SELECT (SELECT module FROM wasmer._modules WHERE id OPERATOR(pg_catalog.=) $1)",
        &[to_sql(id).into()],
    )
    .unwrap_or_else(|e| error!("cannot read the module of instance `{id}`: {e}"))
}

/// Makes sure this backend has loaded instance `id`, loading its registered module if it has not.
/// An id that was never registered is left to the caller, which reports it as not found.
pub fn ensure_loaded(id: Uuid) {
    if runtime::is_loaded(id) {
        return;
    }
    let Some(module) = registered_module(id) else {
        return;
    };
    // Only a superuser can change the table; still, never run bytes under an id they do not have.
    if runtime::instance_id(&module) != id {
        error!("The module registered for instance `{id}` does not match its ID.");
    }
    runtime::load_registered(id, &module);
}

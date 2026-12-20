use pgrx::prelude::*;

extension_sql_file!(
    "../sql/wasmer.sql",
    name = "wasmer_schema",
    requires = [
        instances,
        exported_functions,
        new_instance,
        remove_module,
        invoke_function_noret,
        invoke_function_oneret,
        invoke_function_multiret
    ]
);

// Every generated function carries SET wasmer.module (see wasmer.new_instance). In a connection that
// has not loaded the extension's library, as during a pg_restore, the setting is not declared yet,
// and Postgres lets only a superuser, or a role with SET on it, write it into a function. The
// library declares it as a setting anyone may change, so the grant lets nobody do anything more.
// Grants on parameters belong to the cluster: DROP EXTENSION leaves this one. Here rather than in
// sql/wasmer.sql because sqlfluff cannot parse GRANT ... ON PARAMETER.
extension_sql!(
    "GRANT SET ON PARAMETER wasmer.module TO PUBLIC;",
    name = "grant_set_on_module_tag",
    requires = ["wasmer_schema"]
);

use pgrx::prelude::*;

extension_sql_file!(
    "../sql/wasmer.sql",
    name = "wasmer_schema",
    requires = [
        instances,
        exported_functions,
        new_instance,
        invoke_function_noret,
        invoke_function_oneret,
        invoke_function_multiret
    ]
);

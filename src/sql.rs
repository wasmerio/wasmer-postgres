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

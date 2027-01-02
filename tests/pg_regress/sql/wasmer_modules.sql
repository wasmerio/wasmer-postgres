-- A module loaded in one connection is called from another one, which loads it on first use.
CREATE SCHEMA xconn;
SELECT wasmer.new_instance(tests.wat2wasm(
    '(module (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))'
), 'xconn') AS xconn_id \gset
SELECT size FROM wasmer.modules WHERE id = :'xconn_id';
\c
-- Before anything else: the call applies the function's tag before its body loads the library,
-- which then declares the setting.
SELECT xconn.sum(1, 2);
SELECT count(*) AS loaded_here FROM wasmer.instances;
-- Removing it unregisters it, drops its function and unloads it from this connection.
SELECT wasmer.remove_module(:'xconn_id');
SELECT count(*) AS registered FROM wasmer.modules WHERE id = :'xconn_id';
SELECT count(*) AS functions FROM pg_proc WHERE pronamespace = 'xconn'::regnamespace;
SELECT count(*) AS loaded_here FROM wasmer.instances;
DROP SCHEMA xconn;

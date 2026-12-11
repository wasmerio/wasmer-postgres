-- A module loaded in one connection is called from another one, which loads it on first use.
CREATE SCHEMA xconn;
SELECT wasmer.new_instance(tests.wat2wasm(
    '(module (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))'
), 'xconn') AS xconn_id \gset
SELECT size FROM wasmer.modules WHERE id = :'xconn_id';
\c
SELECT count(*) AS loaded_here FROM wasmer.instances;
SELECT xconn.sum(1, 2);
SELECT count(*) AS loaded_here FROM wasmer.instances;
DROP FUNCTION xconn.sum(integer, integer);
DROP SCHEMA xconn;
DELETE FROM wasmer._modules WHERE namespace = 'xconn';

\getenv abs_srcdir PG_ABS_SRCDIR
BEGIN;
CREATE SCHEMA test;
SELECT wasmer.new_instance(:'abs_srcdir' || '/../wasm/tests.wasm', 'test');
SELECT id, wasm_file = :'abs_srcdir' || '/../wasm/tests.wasm' AS wasm_file_ok FROM wasmer.instances;
SELECT instance_id, name, inputs, outputs FROM wasmer.exported_functions ORDER BY name;
ROLLBACK;

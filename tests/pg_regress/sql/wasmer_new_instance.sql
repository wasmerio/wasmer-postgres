\getenv abs_srcdir PG_ABS_SRCDIR
BEGIN;
CREATE SCHEMA test;
SELECT wasmer.new_instance(pg_read_binary_file(:'abs_srcdir' || '/../wasm/tests.wasm'), 'test');
SELECT id FROM wasmer.instances;
SELECT instance_id, name, inputs, outputs FROM wasmer.exported_functions ORDER BY name;
ROLLBACK;

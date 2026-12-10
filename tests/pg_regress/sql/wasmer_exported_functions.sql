\getenv abs_srcdir PG_ABS_SRCDIR
BEGIN;
CREATE SCHEMA test;
SELECT wasmer.new_instance(pg_read_binary_file(:'abs_srcdir' || '/../wasm/tests.wasm'), 'test');
SELECT pg_typeof(x) AS type, x FROM (SELECT test.sum(1, 2) AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.arity_0() AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.i32_i32(7) AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.i64_i64(7) AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.bool_casted_to_i32() AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.string() AS x) AS T;
SELECT pg_typeof(x) AS type, x FROM (SELECT test.void() AS x) AS T;
ROLLBACK;

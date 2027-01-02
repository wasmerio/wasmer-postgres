-- A database dumped with pg_dump and restored into another one keeps its modules and the functions
-- generated from them: the restored functions load their module on the first call, and
-- wasmer.remove_module still finds them by their tag.
CREATE SCHEMA dumped;
SELECT wasmer.new_instance(tests.wat2wasm(
    '(module'
    '  (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add)'
    '  (func (export "pair") (result i32 i64) i32.const 1 i64.const 2))'
), 'dumped') AS dumped_id \gset

-- The pg_dump and psql of the server under test, which pg_regress points at through PGHOST and
-- PGPORT. \! takes its line as is: the names reach it as environment variables.
SELECT setting AS bindir FROM pg_config WHERE name = 'BINDIR' \gset
\setenv BIN :bindir
\set dumped_db :DBNAME
\setenv DB :dumped_db
SET client_min_messages = warning;
DROP DATABASE IF EXISTS wasmer_restored WITH (FORCE);  -- left over by an interrupted run
RESET client_min_messages;
CREATE DATABASE wasmer_restored TEMPLATE template0;  -- as pg_dump advises
-- Only what goes wrong is printed: the restore stops at its first ERROR.
\! "$BIN/pg_dump" -w "$DB" | "$BIN/psql" -Xqw -v ON_ERROR_STOP=1 -o /dev/null -d wasmer_restored

\c wasmer_restored
SELECT size FROM wasmer.modules WHERE id = :'dumped_id';
SELECT count(*) AS loaded_here FROM wasmer.instances;
SELECT dumped.sum(1, 2);
SELECT * FROM dumped.pair();
SELECT count(*) AS loaded_here FROM wasmer.instances;
SELECT wasmer.remove_module(:'dumped_id');
SELECT count(*) AS functions FROM pg_proc WHERE pronamespace = 'dumped'::regnamespace;

\c :dumped_db
DROP DATABASE wasmer_restored WITH (FORCE);
SELECT wasmer.remove_module(:'dumped_id');
DROP SCHEMA dumped;

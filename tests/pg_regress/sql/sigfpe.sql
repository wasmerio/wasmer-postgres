-- One session: Postgres longjmps out of wasmer's SIGFPE handler, then wasmer must trap again.
CREATE SCHEMA sigfpe;
SELECT wasmer.new_instance(tests.wat2wasm(
    '(module (func (export "boom") unreachable)
             (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))'
), 'sigfpe') IS NOT NULL AS loaded;
-- A wasm call first: from here on wasmer's alternate signal stack is registered.
SELECT sigfpe.sum(0, 1);
SELECT tests.raise_sigfpe();
SELECT sigfpe.sum(1, 2);
SELECT sigfpe.boom();
SELECT sigfpe.sum(40, 2);
SELECT tests.thread_count();
DROP FUNCTION sigfpe.boom(), sigfpe.sum(integer, integer);
DROP SCHEMA sigfpe;
DELETE FROM wasmer._modules WHERE namespace = 'sigfpe';

-- One session: Postgres longjmps out of wasmer's SIGFPE handler, then wasmer must trap again.
SELECT wasmer_new_instance(tests.wat_file(
    '(module (func (export "boom") unreachable)
             (func (export "sum") (param i32 i32) (result i32) local.get 0 local.get 1 i32.add))'
), 'sigfpe') IS NOT NULL AS loaded;
-- A wasm call first: from here on wasmer's alternate signal stack is registered.
SELECT sigfpe_sum(0, 1);
SELECT tests.raise_sigfpe();
SELECT sigfpe_sum(1, 2);
SELECT sigfpe_boom();
SELECT sigfpe_sum(40, 2);
SELECT tests.thread_count();
DROP FUNCTION sigfpe_boom(), sigfpe_sum(integer, integer);

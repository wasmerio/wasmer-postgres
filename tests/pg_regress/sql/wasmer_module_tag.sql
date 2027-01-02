-- A role that is not a superuser recreates its generated function, as pg_restore or a re-run of
-- pg_get_functiondef does, in a connection that has not loaded the extension's library. Its tag,
-- SET wasmer.module, is then not declared yet: writing it takes SET on the parameter.
CREATE ROLE wasmer_tagger;
GRANT USAGE ON SCHEMA wasmer, tests TO wasmer_tagger;
CREATE SCHEMA tagged AUTHORIZATION wasmer_tagger;
SET ROLE wasmer_tagger;
SELECT wasmer.new_instance(tests.wat2wasm(
    '(module (func (export "one") (result i32) i32.const 1))'
), 'tagged') AS tagged_id \gset
SELECT pg_get_functiondef('tagged.one'::regproc) AS definition \gset
\c
SET ROLE wasmer_tagger;
DROP FUNCTION tagged.one();
SELECT :'definition' \gexec
-- The call applies the tag before its body loads the library, which then declares the setting.
SELECT tagged.one();
SELECT wasmer.remove_module(:'tagged_id');
RESET ROLE;
DROP SCHEMA tagged;
DROP OWNED BY wasmer_tagger;
DROP ROLE wasmer_tagger;

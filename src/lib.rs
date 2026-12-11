use pgrx::prelude::*;

mod catalog;
mod modules;
mod runtime;
mod sql;

pg_module_magic!(name, version);

#[cfg(any(test, feature = "pg_test"))]
#[pg_schema]
mod tests {
    use pgrx::prelude::*;

    use crate::runtime;

    const TESTS_WASM: &[u8] = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/wasm/tests.wasm"
    ));

    /// Compiles WAT to a module for `wasmer.new_instance`, from `#[pg_test]`s and from regress
    /// files alike.
    #[pg_extern]
    fn wat2wasm(wat: &str) -> Vec<u8> {
        wasmer::wat2wasm(wat.as_bytes())
            .unwrap_or_else(|e| error!("invalid WAT: {e}"))
            .into_owned()
    }

    /// Number of threads in this backend (Linux only; -1 elsewhere).
    #[pg_extern]
    fn thread_count() -> i64 {
        std::fs::read_dir("/proc/self/task").map_or(-1, |tasks| tasks.count() as i64)
    }

    /// Bitmask of the fault signals currently blocked in this backend: must always be 0.
    ///
    /// When Postgres's SIGFPE handler `siglongjmp`s out of wasmer's handler, the kernel never
    /// restores the signal mask. It stays clean only because wasmer installs its handlers with
    /// `SA_NODEFER`. A leaked mask would otherwise only show on the next fault, by killing the
    /// backend.
    ///
    /// Only meaningful where the ERROR is caught below the top level, as `error_of` does: an
    /// ERROR that reaches the backend's main loop has its mask restored by Postgres, so the same
    /// check in a regress file could never fail.
    #[pg_extern]
    fn blocked_signals() -> i64 {
        // SAFETY: reads the calling thread's mask into a local sigset.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), &mut set);
            [libc::SIGFPE, libc::SIGSEGV, libc::SIGILL, libc::SIGBUS]
                .iter()
                .enumerate()
                .map(|(bit, signal)| i64::from(libc::sigismember(&set, *signal) == 1) << bit)
                .sum()
        }
    }

    /// Installs wasmer's handlers (first `Store`), then raises SIGFPE outside wasm code.
    #[pg_extern]
    fn raise_sigfpe() {
        let _store = wasmer::Store::new(wasmer::Engine::default());
        // SAFETY: raising a signal whose handler Postgres installed.
        unsafe { libc::raise(libc::SIGFPE) };
    }

    /// Unloads every instance of this backend, so that the next call behaves as in a new
    /// connection.
    #[pg_extern]
    fn forget_instances() {
        runtime::forget_instances();
    }

    /// Creates schema `namespace` (a plain lowercase name) and loads `wat` into it. Returns the
    /// instance id as text, as error messages print it.
    fn load(wat: &str, namespace: &str) -> String {
        Spi::run(&format!("CREATE SCHEMA {namespace}")).unwrap();
        Spi::get_one_with_args::<String>(
            "SELECT wasmer.new_instance(tests.wat2wasm($1), $2)::text",
            &[wat.into(), namespace.into()],
        )
        .unwrap()
        .expect("wasmer.new_instance never returns NULL")
    }

    /// Runs `sql` and returns the primary message of the ERROR it raises.
    fn error_of(sql: &str) -> String {
        use pg_sys::panic::CaughtError;
        PgTryBuilder::new(|| {
            Spi::run(sql).unwrap();
            String::from("no error")
        })
        .catch_others(|cause| match cause {
            CaughtError::PostgresError(report)
            | CaughtError::ErrorReport(report)
            | CaughtError::RustPanic {
                ereport: report, ..
            } => report.message().to_owned(),
        })
        .execute()
    }

    /// Asserts that the expression `sql` raises `insufficient_privilege`. The ERROR is caught in a
    /// subtransaction, so whatever `sql` did before it is undone, as it would be for a caller.
    fn refused(sql: &str) {
        Spi::run(&format!(
            "DO $do$ BEGIN PERFORM {sql}; RAISE 'not refused'; \
             EXCEPTION WHEN insufficient_privilege THEN NULL; END $do$"
        ))
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }

    fn sum_still_works() {
        let id = runtime::new_instance(TESTS_WASM);
        assert_eq!(runtime::invoke_function_oneret(id, "sum", &[1, 2]), 3);
        assert_eq!(blocked_signals(), 0);
    }

    #[pg_test]
    fn runtime_sum() {
        assert_eq!(blocked_signals(), 0);
        sum_still_works();
    }

    #[pg_test]
    fn generated_functions() {
        Spi::run("CREATE SCHEMA test").unwrap();
        Spi::run_with_args(
            "SELECT wasmer.new_instance($1, 'test')",
            &[TESTS_WASM.into()],
        )
        .unwrap();
        assert_eq!(Spi::get_one::<i32>("SELECT test.sum(1, 2)"), Ok(Some(3)));
        assert_eq!(Spi::get_one::<i32>("SELECT test.arity_0()"), Ok(Some(42)));
        assert_eq!(Spi::get_one::<i64>("SELECT test.i64_i64(7)"), Ok(Some(7)));
        assert_eq!(
            Spi::get_one::<String>("SELECT pg_typeof(test.void())::text"),
            Ok(Some("void".into()))
        );
        assert_eq!(
            Spi::get_one::<bool>("SELECT to_regproc('test.f32_f32') IS NULL"),
            Ok(Some(true))
        );
        assert_eq!(
            Spi::get_one::<bool>(
                "SELECT bool_and(proisstrict) FROM pg_proc WHERE pronamespace = 'test'::regnamespace"
            ),
            Ok(Some(true))
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(1))
        );
        // Instance ids are uuids everywhere.
        assert_eq!(
            Spi::get_one_with_args::<String>(
                "SELECT format('%s %s %s', \
                   pg_typeof(wasmer.new_instance($1, 'test')), \
                   (SELECT pg_typeof(id) FROM wasmer.instances), \
                   (SELECT DISTINCT pg_typeof(instance_id) FROM wasmer.exported_functions))",
                &[TESTS_WASM.into()],
            ),
            Ok(Some("uuid uuid uuid".into()))
        );
    }

    /// An export with a parameter or result that is neither `i32` nor `i64` is listed, with NULL
    /// for each such type, but gets no function: it could only raise an ERROR.
    #[pg_test]
    fn unsupported_types_get_no_function() {
        load(
            r#"(module (func (export "ok") (param i32 i64) (result i64) local.get 1)
                       (func (export "f32_param") (param i32 f32))
                       (func (export "f64_result") (result f64) f64.const 1)
                       (func (export "vec") (param v128))
                       (func (export "ref") (result externref) ref.null extern))"#,
            "unsup",
        );
        assert_eq!(
            Spi::get_one::<i64>(
                "SELECT count(*) FROM pg_proc WHERE pronamespace = 'unsup'::regnamespace"
            ),
            Ok(Some(1))
        );
        assert_eq!(Spi::get_one::<i64>("SELECT unsup.ok(1, 2)"), Ok(Some(2)));
        assert_eq!(
            Spi::get_one::<String>(
                "SELECT string_agg(format('%s %s %s', name, inputs, outputs), '; ' ORDER BY name) \
                 FROM wasmer.exported_functions"
            ),
            Ok(Some(
                "f32_param {int4,NULL} {}; f64_result {} {NULL}; ok {int4,int8} {int8}; \
                 ref {} {NULL}; vec {NULL} {}"
                    .into()
            ))
        );
    }

    /// The namespace names an existing schema, taken as is (no case folding): a missing one is
    /// an ERROR raised before the module is even loaded. A mixed-case namespace has to be quoted
    /// at call time.
    #[pg_test]
    fn namespace_is_an_existing_schema() {
        assert_eq!(
            error_of("SELECT wasmer.new_instance(''::bytea, 'MyNs')"),
            r#"wasmer.new_instance: schema "MyNs" does not exist"#
        );
        assert_eq!(
            error_of("SELECT wasmer.new_instance(''::bytea, NULL)"),
            "wasmer.new_instance: namespace must not be NULL"
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(0))
        );
        Spi::run(r#"CREATE SCHEMA "MyNs""#).unwrap();
        for _ in 0..2 {
            Spi::run_with_args(
                "SELECT wasmer.new_instance($1, 'MyNs')",
                &[TESTS_WASM.into()],
            )
            .unwrap();
        }
        assert_eq!(
            Spi::get_one::<i32>(r#"SELECT "MyNs".sum(1, 2)"#),
            Ok(Some(3))
        );
    }

    /// Loading a module must not leave a thread in the backend (see `runtime::compile`).
    /// Linux only: `thread_count` reads `/proc`.
    #[pg_test]
    fn compile_leaves_no_thread() {
        assert_eq!(thread_count(), 1);
        runtime::new_instance(TESTS_WASM);
        // wasmer's per-compile pool thread exits on its own shortly after the compile
        for _ in 0..100 {
            if thread_count() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(thread_count(), 1);
    }

    /// Every fault wasmer handles itself must surface as an ERROR and leave the backend usable.
    /// On x86-64: `unreachable` is SIGILL, and so is the signed division by zero, which Cranelift
    /// checks explicitly. The signed overflow and the unsigned division by zero are left to the
    /// CPU and arrive as a hardware SIGFPE raised in wasm code, the one signal wasmer shares with
    /// a Postgres handler. The out-of-bounds load is a SIGSEGV on a guard page. The runaway
    /// recursion overflows wasmer's own stack, so its handler has to run on the alternate signal
    /// stack.
    #[pg_test]
    fn traps_raise_errors_and_the_backend_survives() {
        let id = load(
            r#"(module (memory 1)
                 (func (export "boom") unreachable)
                 (func (export "div") (param i32 i32) (result i32) local.get 0 local.get 1 i32.div_s)
                 (func (export "divu") (param i32 i32) (result i32) local.get 0 local.get 1 i32.div_u)
                 (func (export "oob") (result i32) i32.const -1 i32.load)
                 (func $f (export "recurse") (param i32) (result i32) local.get 0 call $f))"#,
            "trap",
        );
        for (sql, export, trap) in [
            ("SELECT trap.boom()", "boom", "unreachable"),
            ("SELECT trap.div(7, 0)", "div", "integer divide by zero"),
            (
                "SELECT trap.div(-2147483648, -1)",
                "div",
                "integer overflow",
            ),
            ("SELECT trap.divu(7, 0)", "divu", "integer divide by zero"),
            ("SELECT trap.oob()", "oob", "out of bounds memory access"),
            ("SELECT trap.recurse(0)", "recurse", "call stack exhausted"),
        ] {
            assert_eq!(
                error_of(sql),
                format!(
                    "Failed to call the `{export}` exported function of instance `{id}`: {trap}"
                )
            );
            assert_eq!(blocked_signals(), 0);
            assert_eq!(Spi::get_one::<i32>("SELECT trap.div(42, 2)"), Ok(Some(21)));
        }
        sum_still_works();
    }

    /// A SIGFPE raised outside wasm code is not wasmer's: it must be forwarded to Postgres.
    #[pg_test(error = "floating-point exception")]
    fn sigfpe_reaches_postgres() {
        Spi::run("SELECT tests.raise_sigfpe()").unwrap();
    }

    /// ... and wasmer must still work after Postgres `siglongjmp`ed out of its handler. A wasm
    /// call comes first because that is the usual order, and the harder one: wasmer registers its
    /// alternate signal stack on the first call, so from then on Postgres's handler runs on that
    /// stack and jumps off it.
    #[pg_test]
    fn wasm_survives_sigfpe() {
        sum_still_works();
        assert_eq!(
            error_of("SELECT tests.raise_sigfpe()"),
            "floating-point exception"
        );
        sum_still_works();
    }

    /// 0.1.0 stopped at 10 parameters. The limit is now Postgres's own: 100 parameters per
    /// function. An export beyond it is skipped.
    #[pg_test]
    fn parameter_limit() {
        let params = |n: usize| "i32 ".repeat(n);
        load(
            &format!(
                r#"(module (func (export "fits") (param {}) (result i32) local.get 99)
                           (func (export "too_many") (param {}) (result i32) local.get 100))"#,
                params(100),
                params(101)
            ),
            "params",
        );
        let arguments = (1..=100)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(
            Spi::get_one::<i32>(&format!("SELECT params.fits({arguments})")),
            Ok(Some(100))
        );
        assert_eq!(
            Spi::get_one::<bool>("SELECT to_regproc('params.too_many') IS NULL"),
            Ok(Some(true))
        );
    }

    #[pg_test]
    fn many_parameters() {
        load(
            r#"(module (func (export "last") (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i64) (result i64) local.get 11))"#,
            "wide",
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT wide.last(1,2,3,4,5,6,7,8,9,10,11,12)"),
            Ok(Some(12))
        );
    }

    /// Documents a limitation: wasm code never checks for interrupts, so a cancel or a timeout
    /// only takes effect once the export has returned. The timeout is armed from Rust because
    /// `SET statement_timeout` only arms the timer for the next top-level statement. `spin(2^33)`
    /// takes well over a second; the elapsed-time assertion is what shows the interrupt waited.
    /// Flip the assertion when wasm execution becomes interruptible.
    #[pg_test]
    fn cancel_is_deferred_until_wasm_returns() {
        load(
            r#"(module (func (export "spin") (param i64) (result i64) (local i64)
                 (block (loop local.get 1 local.get 0 i64.ge_u br_if 1
                              local.get 1 i64.const 1 i64.add local.set 1 br 0))
                 local.get 1))"#,
            "cancel",
        );
        assert_eq!(Spi::get_one::<i64>("SELECT cancel.spin(10)"), Ok(Some(10)));
        // SAFETY: STATEMENT_TIMEOUT is registered in every backend by InitPostgres.
        unsafe { pg_sys::enable_timeout_after(pg_sys::TimeoutId::STATEMENT_TIMEOUT, 50) };
        let start = std::time::Instant::now();
        let message = error_of("SELECT cancel.spin(8589934592)");
        let elapsed = start.elapsed();
        assert_eq!(message, "canceling statement due to statement timeout");
        assert!(
            elapsed >= std::time::Duration::from_secs(1),
            "ran only {elapsed:?}"
        );
        assert_eq!(thread_count(), 1);
        sum_still_works();
    }

    /// `RETURNS int4,int8` is not SQL: several results become OUT parameters `r0`, `r1`, …
    #[pg_test]
    fn multi_value_export_returns_a_record() {
        load(
            r#"(module (func (export "pair") (result i32 i64) i32.const 1 i64.const 2)
                       (func (export "divmod") (param i32 i32) (result i32 i32)
                         local.get 0 local.get 1 i32.div_s local.get 0 local.get 1 i32.rem_s))"#,
            "mv",
        );
        assert_eq!(
            Spi::get_two::<i32, i64>("SELECT r0, r1 FROM mv.pair()"),
            Ok((Some(1), Some(2)))
        );
        assert_eq!(
            Spi::get_one::<String>(
                "SELECT format('%s %s', pg_typeof(r0), pg_typeof(r1)) FROM mv.pair()"
            ),
            Ok(Some("integer bigint".into()))
        );
        assert_eq!(
            Spi::get_two::<i32, i32>("SELECT r0, r1 FROM mv.divmod(17, 5)"),
            Ok((Some(3), Some(2)))
        );
        assert_eq!(
            Spi::get_two::<i32, i32>("SELECT r0, r1 FROM mv.divmod(17, NULL)"),
            Ok((None, None))
        );
    }

    /// A NULL argument makes the generated function return NULL without calling the export.
    #[pg_test]
    fn null_argument_skips_the_call() {
        load(
            r#"(module (global $calls (mut i32) (i32.const 0))
                 (func (export "bump") (param i32) global.get $calls i32.const 1 i32.add global.set $calls)
                 (func (export "add") (param i32 i32) (result i32)
                   global.get $calls i32.const 1 i32.add global.set $calls local.get 0 local.get 1 i32.add)
                 (func (export "calls") (result i32) global.get $calls))"#,
            "nul",
        );
        Spi::run("SELECT nul.bump(NULL)").unwrap();
        assert_eq!(Spi::get_one::<i32>("SELECT nul.add(1, NULL)"), Ok(None));
        assert_eq!(Spi::get_one::<i32>("SELECT nul.calls()"), Ok(Some(0)));
        Spi::run("SELECT nul.bump(0)").unwrap();
        assert_eq!(Spi::get_one::<i32>("SELECT nul.add(1, 2)"), Ok(Some(3)));
        assert_eq!(Spi::get_one::<i32>("SELECT nul.calls()"), Ok(Some(2)));
    }

    /// `USAGE` on schema `wasmer` is all a role needs to load modules, call the generated
    /// functions and read the views.
    #[pg_test]
    fn usage_on_the_schema_is_enough() {
        Spi::run("CREATE ROLE wasmer_user").unwrap();
        Spi::run("GRANT USAGE ON SCHEMA wasmer, tests TO wasmer_user").unwrap();
        Spi::run("CREATE SCHEMA mine AUTHORIZATION wasmer_user").unwrap();
        Spi::run("SET LOCAL ROLE wasmer_user").unwrap();
        Spi::run(
            r#"SELECT wasmer.new_instance(tests.wat2wasm('(module (func (export "one") (result i32) i32.const 1))'), 'mine')"#,
        )
        .unwrap();
        assert_eq!(Spi::get_one::<i32>("SELECT mine.one()"), Ok(Some(1)));
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(1))
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.exported_functions"),
            Ok(Some(1))
        );
    }

    /// A module is registered when it is loaded, and another connection loads it on the first
    /// call to one of its functions. Its state starts afresh there: instances are per connection.
    #[pg_test]
    fn registered_modules_load_on_first_call() {
        let id = load(
            r#"(module (global $calls (mut i32) (i32.const 0))
                 (func (export "bump") (result i32)
                   global.get $calls i32.const 1 i32.add global.set $calls global.get $calls))"#,
            "lazy",
        );
        assert_eq!(Spi::get_one::<i32>("SELECT lazy.bump()"), Ok(Some(1)));
        assert_eq!(Spi::get_one::<i32>("SELECT lazy.bump()"), Ok(Some(2)));
        assert_eq!(
            Spi::get_one::<String>("SELECT format('%s %s', id, size > 0) FROM wasmer.modules"),
            Ok(Some(format!("{id} t")))
        );

        Spi::run("SELECT tests.forget_instances()").unwrap();
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(0))
        );
        assert_eq!(Spi::get_one::<i32>("SELECT lazy.bump()"), Ok(Some(1)));
        assert_eq!(
            Spi::get_one::<String>("SELECT id::text FROM wasmer.instances"),
            Ok(Some(id))
        );

        // Loading the same module into another namespace keeps the one row.
        Spi::run("CREATE SCHEMA lazier").unwrap();
        Spi::run("SELECT wasmer.new_instance(module, 'lazier') FROM wasmer._modules").unwrap();
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.modules"),
            Ok(Some(1))
        );
    }

    /// Only the extension touches `wasmer._modules`. A role with `USAGE` registers modules and gets
    /// them loaded in a new connection, but cannot read or change the table. The
    /// load runs as the table's owner, so a hostile `search_path` must not reach it: here a
    /// `uuid = uuid` operator that comes before the built-in one.
    #[pg_test]
    fn registered_modules_are_private() {
        Spi::run("CREATE ROLE wasmer_user").unwrap();
        Spi::run("GRANT USAGE ON SCHEMA wasmer, tests TO wasmer_user").unwrap();
        Spi::run("CREATE SCHEMA mine AUTHORIZATION wasmer_user").unwrap();
        Spi::run("CREATE SCHEMA hostile").unwrap();
        Spi::run(
            "CREATE FUNCTION hostile.uuid_eq(uuid, uuid) RETURNS bool LANGUAGE plpgsql \
             AS $$ BEGIN RAISE EXCEPTION 'hijacked as %', current_user; END $$",
        )
        .unwrap();
        Spi::run(
            "CREATE OPERATOR hostile.= (LEFTARG = uuid, RIGHTARG = uuid, FUNCTION = hostile.uuid_eq)",
        )
        .unwrap();
        Spi::run("GRANT USAGE ON SCHEMA hostile TO wasmer_user").unwrap();

        Spi::run("SET LOCAL ROLE wasmer_user").unwrap();
        Spi::run(
            r#"SELECT wasmer.new_instance(tests.wat2wasm('(module (func (export "one") (result i32) i32.const 1))'), 'mine')"#,
        )
        .unwrap();
        let id = Spi::get_one::<String>("SELECT id::text FROM wasmer.modules")
            .unwrap()
            .unwrap();
        for sql in [
            "SELECT count(*) FROM wasmer._modules",
            "INSERT INTO wasmer._modules VALUES (gen_random_uuid(), '\\x00')",
            "UPDATE wasmer._modules SET module = '\\x00'",
            "DELETE FROM wasmer._modules",
            "TRUNCATE wasmer._modules",
        ] {
            assert_eq!(
                error_of(sql),
                "permission denied for table _modules",
                "{sql}"
            );
        }
        // The view is simple enough to be automatically updatable, through its owner's rights on
        // the table: only its own privileges, SELECT alone, keep writes out.
        for sql in [
            "INSERT INTO wasmer.modules (id) VALUES (gen_random_uuid())",
            "UPDATE wasmer.modules SET id = gen_random_uuid()",
            "DELETE FROM wasmer.modules",
        ] {
            assert_eq!(error_of(sql), "permission denied for view modules", "{sql}");
        }
        assert_eq!(
            Spi::get_one::<String>("SELECT id::text FROM wasmer.modules"),
            Ok(Some(id))
        );

        Spi::run("SET LOCAL search_path = hostile, pg_catalog").unwrap();
        Spi::run("SELECT tests.forget_instances()").unwrap();
        assert_eq!(Spi::get_one::<i32>("SELECT mine.one()"), Ok(Some(1)));
        assert_eq!(
            Spi::get_one::<String>("SELECT current_user::pg_catalog.text"),
            Ok(Some("wasmer_user".into()))
        );
    }

    /// The bytes of a registered module must hash to its id, or they are never run; an id that was
    /// never registered is not found, as before.
    #[pg_test]
    fn registered_module_must_match_its_id() {
        let id = load(
            r#"(module (func (export "one") (result i32) i32.const 1))"#,
            "tampered",
        );
        Spi::run(
            r#"UPDATE wasmer._modules SET module = tests.wat2wasm('(module (func (export "one") (result i32) i32.const 2))')"#,
        )
        .unwrap();
        Spi::run("SELECT tests.forget_instances()").unwrap();
        assert_eq!(
            error_of("SELECT tampered.one()"),
            format!("The module registered for instance `{id}` does not match its ID.")
        );
        Spi::run("DELETE FROM wasmer._modules").unwrap();
        assert_eq!(
            error_of("SELECT tampered.one()"),
            format!("Instance with ID `{id}` isn't found.")
        );
    }

    /// Neither `wasmer.new_instance` nor the functions it generates resolve anything through the
    /// caller's `search_path`. Here it holds a `cardinality(text[])`, which a call on `text[]`
    /// prefers to the polymorphic built-in even when `pg_catalog` comes first, and, ahead of
    /// `pg_catalog`, domains named like the integer types that reject every positive value.
    #[pg_test]
    fn search_path_cannot_hijack() {
        Spi::run("CREATE SCHEMA hostile").unwrap();
        Spi::run(
            "CREATE FUNCTION hostile.cardinality(text[]) RETURNS int4 LANGUAGE sql AS 'SELECT 0'",
        )
        .unwrap();
        Spi::run("CREATE DOMAIN hostile.int4 AS pg_catalog.int4 CHECK (VALUE < 0)").unwrap();
        Spi::run("CREATE DOMAIN hostile.int8 AS pg_catalog.int8 CHECK (VALUE < 0)").unwrap();
        Spi::run("SET LOCAL search_path = hostile, pg_catalog").unwrap();
        load(
            r#"(module (func (export "sum") (param i32 i64) (result i64)
                         local.get 0 i64.extend_i32_s local.get 1 i64.add)
                       (func (export "pair") (param i32) (result i32 i64)
                         local.get 0 local.get 0 i64.extend_i32_s))"#,
            "safe",
        );
        assert_eq!(
            Spi::get_one::<String>(
                "SELECT pg_catalog.pg_get_function_arguments('safe.sum'::pg_catalog.regproc)"
            ),
            Ok(Some("integer, bigint".into()))
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT safe.sum(1, 2::pg_catalog.int8)"),
            Ok(Some(3))
        );
        assert_eq!(
            Spi::get_two::<i32, i64>("SELECT r0, r1 FROM safe.pair(5)"),
            Ok((Some(5), Some(5)))
        );
    }

    /// Each entry point takes only the exports with its number of results, and only integer
    /// results; both are checked before the export runs.
    #[pg_test]
    fn result_count_and_type_are_checked() {
        let id = load(
            r#"(module (global $calls (mut i32) (i32.const 0))
                 (func (export "none") global.get $calls i32.const 1 i32.add global.set $calls)
                 (func (export "one") (result i32) global.get $calls)
                 (func (export "two") (result i32 i32) global.get $calls global.get $calls)
                 (func (export "float") (result f32) f32.const 1.5)
                 (func (export "vec") (param v128))
                 (func (export "vec_result") (result v128) v128.const i64x2 0 0)
                 (func (export "ref") (param externref)))"#,
            "res",
        );
        let sql_with = |entry: &str, export: &str, arguments: &str| {
            format!(
                "SELECT format('%s', wasmer._invoke_function_{entry}('{id}', '{export}', ARRAY[{arguments}]::int8[]))"
            )
        };
        let sql = |entry: &str, export: &str| sql_with(entry, export, "");
        let call = |entry: &str, export: &str| Spi::get_one::<String>(&sql(entry, export));
        let error = |entry: &str, export: &str| error_of(&sql(entry, export));
        let prefix = |export: &str| {
            format!("Failed to call the `{export}` exported function of instance `{id}`: ")
        };
        for (entry, export, count, expected) in [
            ("noret", "one", 1, 0),
            ("noret", "two", 2, 0),
            ("oneret", "none", 0, 1),
            ("oneret", "two", 2, 1),
        ] {
            assert_eq!(
                error(entry, export),
                format!(
                    "{}It returns {count} values, expected {expected}.",
                    prefix(export)
                )
            );
        }
        // The type that is not supported is named, whatever it is.
        for (entry, export, arguments, what) in [
            ("oneret", "float", "", "results has type `f32`"),
            ("multiret", "float", "", "results has type `f32`"),
            ("oneret", "vec_result", "", "results has type `v128`"),
            ("noret", "vec", "0", "parameters has type `v128`"),
            ("noret", "ref", "0", "parameters has type `externref`"),
        ] {
            assert_eq!(
                error_of(&sql_with(entry, export, arguments)),
                format!(
                    "{}Cannot call it because one of its {what}, which is not supported yet by the Postgres extension.",
                    prefix(export)
                )
            );
        }
        // None of the refused calls ran `none`.
        assert_eq!(call("oneret", "one"), Ok(Some("0".into())));
        assert_eq!(call("noret", "none"), Ok(Some("".into())));
        assert_eq!(call("oneret", "one"), Ok(Some("1".into())));
        assert_eq!(call("multiret", "two"), Ok(Some("{1,1}".into())));
        assert_eq!(call("multiret", "one"), Ok(Some("{1}".into())));
        assert_eq!(call("multiret", "none"), Ok(Some("{}".into())));
    }

    /// OUT parameters count towards the 100 arguments of a Postgres function.
    #[pg_test]
    fn parameter_limit_counts_results() {
        let params = |n: usize| "i32 ".repeat(n);
        load(
            &format!(
                r#"(module (func (export "fits") (param {}) (result i32 i32 i32) local.get 0 local.get 1 local.get 96)
                           (func (export "too_many") (param {}) (result i32 i32 i32 i32)
                             i32.const 0 i32.const 0 i32.const 0 i32.const 0))"#,
                params(97),
                params(97)
            ),
            "outs",
        );
        let arguments = (1..=97)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        assert_eq!(
            Spi::get_one::<i32>(&format!("SELECT r2 FROM outs.fits({arguments})")),
            Ok(Some(97))
        );
        assert_eq!(
            Spi::get_one::<bool>("SELECT to_regproc('outs.too_many') IS NULL"),
            Ok(Some(true))
        );
    }

    /// An export name is arbitrary text chosen by whoever built the module. It must reach the
    /// generated function as data only, whatever quoting characters it contains.
    #[pg_test]
    fn export_name_cannot_inject_sql() {
        load(
            r#"(module
                 (func (export "a$F$b") (result i32) i32.const 5)
                 (func (export "q'$$\\") (result i32) i32.const 6)
                 (func (export "x$F$ LANGUAGE plpgsql SET check_function_bodies = off; CREATE TABLE injected (); --")
                   (result i32) i32.const 7))"#,
            "inj",
        );
        assert_eq!(Spi::get_one::<i32>(r#"SELECT inj."a$F$b"()"#), Ok(Some(5)));
        assert_eq!(Spi::get_one::<i32>(r#"SELECT inj."q'$$\"()"#), Ok(Some(6)));
        assert_eq!(
            Spi::get_one::<bool>("SELECT to_regclass('injected') IS NULL"),
            Ok(Some(true))
        );
        assert_eq!(
            Spi::get_one::<i64>(
                "SELECT count(*) FROM pg_proc WHERE pronamespace = 'inj'::regnamespace"
            ),
            Ok(Some(3))
        );
    }

    /// A module that cannot be loaded is an ERROR with a SQLSTATE that says which step failed, and
    /// it leaves no instance behind.
    #[pg_test]
    fn failed_load_raises() {
        Spi::run("CREATE SCHEMA failed").unwrap();
        assert!(
            error_of("SELECT wasmer.new_instance('\\x00'::bytea, 'failed')")
                .starts_with("wasmer.new_instance: cannot compile the module: ")
        );
        assert!(
            error_of(
                r#"SELECT wasmer.new_instance(tests.wat2wasm('(module (import "env" "f" (func)))'), 'failed')"#
            )
            .starts_with("wasmer.new_instance: cannot instantiate the module: ")
        );
        assert_eq!(
            error_of("SELECT wasmer.new_instance(NULL, 'failed')"),
            "wasmer.new_instance: module must not be NULL"
        );
        // An exception block only catches its own SQLSTATE: any other one fails the test.
        for (module, sqlstate) in [
            ("'\\x00'::bytea", "invalid_binary_representation"),
            (
                r#"tests.wat2wasm('(module (func $s unreachable) (start $s))')"#,
                "external_routine_exception",
            ),
            ("NULL", "null_value_not_allowed"),
        ] {
            Spi::run(&format!(
                "DO $$ BEGIN PERFORM wasmer.new_instance({module}, 'failed'); \
                 EXCEPTION WHEN {sqlstate} THEN NULL; END $$"
            ))
            .unwrap();
        }
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(0))
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.modules"),
            Ok(Some(0))
        );
    }

    /// `wasmer.remove_module` unregisters a module and drops the functions generated for it, in
    /// every schema, and nothing else: not a function of the user's, nor one that another module
    /// has since replaced. It unloads the instance from this connection.
    #[pg_test]
    fn remove_module_drops_its_functions() {
        let module = r#"(module (func (export "one") (result i32) i32.const 1)
                                (func (export "add") (param i32 i64) (result i64)
                                  local.get 0 i64.extend_i32_s local.get 1 i64.add)
                                (func (export "pair") (result i32 i32) i32.const 1 i32.const 2)
                                (func (export "nothing")))"#;
        let id = load(module, "rm");
        Spi::run("CREATE FUNCTION rm.mine() RETURNS int LANGUAGE sql AS 'SELECT 7'").unwrap();
        // Another module whose `one` replaces this module's.
        let other = load(
            r#"(module (func (export "one") (result i32) i32.const 11)
                       (func (export "two") (result i32) i32.const 2))"#,
            "rm_other",
        );
        Spi::run_with_args(
            "SELECT wasmer.new_instance(module, 'rm') FROM wasmer._modules WHERE id = $1::uuid",
            &[other.as_str().into()],
        )
        .unwrap();
        // This module once more, in a second namespace.
        Spi::run("CREATE SCHEMA rm_too").unwrap();
        Spi::run_with_args(
            "SELECT wasmer.new_instance(tests.wat2wasm($1), 'rm_too')",
            &[module.into()],
        )
        .unwrap();
        let functions = |namespace: &str| {
            Spi::get_one_with_args::<String>(
                "SELECT coalesce(string_agg(proname, ',' ORDER BY proname), '') \
                 FROM pg_proc WHERE pronamespace = $1::regnamespace",
                &[namespace.into()],
            )
            .unwrap()
            .unwrap()
        };
        let remove = |id: &str| {
            Spi::get_one_with_args::<bool>("SELECT wasmer.remove_module($1::uuid)", &[id.into()])
                .unwrap()
                .unwrap()
        };
        assert_eq!(functions("rm"), "add,mine,nothing,one,pair,two");
        assert_eq!(functions("rm_too"), "add,nothing,one,pair");

        assert!(remove(&id));
        assert_eq!(functions("rm"), "mine,one,two");
        assert_eq!(functions("rm_too"), "");
        assert_eq!(Spi::get_one::<i32>("SELECT rm.one()"), Ok(Some(11)));
        assert_eq!(
            Spi::get_one::<String>(
                "SELECT string_agg(id::text, ',' ORDER BY id) FROM wasmer.instances"
            ),
            Ok(Some(other.clone()))
        );
        assert_eq!(
            Spi::get_one::<String>("SELECT string_agg(id::text, ',') FROM wasmer.modules"),
            Ok(Some(other.clone()))
        );
        assert!(!remove(&id));

        assert!(remove(&other));
        assert_eq!(functions("rm"), "mine");
        assert_eq!(functions("rm_other"), "");
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.modules"),
            Ok(Some(0))
        );
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(0))
        );
        assert_eq!(
            error_of("SELECT wasmer.remove_module(NULL)"),
            "wasmer.remove_module: id must not be NULL"
        );
    }

    /// The functions are dropped with the caller's rights. Two roles that load the same module into
    /// their own schemas share it, so neither can remove it while the other's functions are there:
    /// the refused call removes nothing. Once one of them has dropped its functions, the other
    /// removes the module.
    #[pg_test]
    fn remove_module_needs_to_drop_every_function() {
        let wat = r#"(module (func (export "one") (result i32) i32.const 1))"#;
        for owner in ["wasmer_alice", "wasmer_bob"] {
            Spi::run(&format!("CREATE ROLE {owner}")).unwrap();
            Spi::run(&format!("GRANT USAGE ON SCHEMA wasmer, tests TO {owner}")).unwrap();
            Spi::run(&format!("CREATE SCHEMA {owner} AUTHORIZATION {owner}")).unwrap();
            Spi::run(&format!("SET LOCAL ROLE {owner}")).unwrap();
            Spi::run_with_args(
                "SELECT wasmer.new_instance(tests.wat2wasm($1), current_user)",
                &[wat.into()],
            )
            .unwrap();
            Spi::run("RESET ROLE").unwrap();
        }
        let id = Spi::get_one::<String>("SELECT id::text FROM wasmer.modules")
            .unwrap()
            .unwrap();
        let remove = format!("wasmer.remove_module('{id}')");
        let registered = || {
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.modules")
                .unwrap()
                .unwrap()
        };

        for me in ["wasmer_alice", "wasmer_bob"] {
            Spi::run(&format!("SET LOCAL ROLE {me}")).unwrap();
            refused(&remove);
            Spi::run("RESET ROLE").unwrap();
            assert_eq!(registered(), 1);
            assert_eq!(
                Spi::get_one::<i32>("SELECT wasmer_alice.one() + wasmer_bob.one()"),
                Ok(Some(2))
            );
        }

        Spi::run("SET LOCAL ROLE wasmer_bob").unwrap();
        Spi::run("DROP FUNCTION wasmer_bob.one()").unwrap();
        Spi::run("SET LOCAL ROLE wasmer_alice").unwrap();
        assert_eq!(
            Spi::get_one::<bool>(&format!("SELECT {remove}")),
            Ok(Some(true))
        );
        assert_eq!(registered(), 0);
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(0))
        );
        assert_eq!(
            Spi::get_one::<bool>("SELECT to_regproc('wasmer_alice.one') IS NULL"),
            Ok(Some(true))
        );
    }

    #[pg_test]
    fn same_bytes_keep_one_row() {
        let first = runtime::new_instance(TESTS_WASM);
        assert_eq!(first, runtime::new_instance(TESTS_WASM));
        assert_eq!(
            Spi::get_one::<i64>("SELECT count(*) FROM wasmer.instances"),
            Ok(Some(1))
        );
    }
}

/// Required by `cargo pgrx test`; must stay at the crate root.
#[cfg(test)]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    #[must_use]
    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![]
    }
}

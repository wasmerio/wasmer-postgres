use pgrx::prelude::*;

mod catalog;
mod guc;
mod modules;
mod runtime;
mod sql;

pg_module_magic!(name, version);

#[pg_guard]
pub extern "C-unwind" fn _PG_init() {
    guc::init();
}

#[cfg(any(test, feature = "pg_test"))]
#[pg_schema]
mod tests {
    use std::panic::UnwindSafe;

    use pgrx::pg_sys::panic::{CaughtError, ErrorReportWithLevel};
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

    /// Runs a statement. The SQL is a `format!` string (inline captures only, so a literal `{` is
    /// written `{{`); the arguments after it are bound to `$1`, `$2`, … Panics with the SQL on an
    /// SPI error.
    macro_rules! sql {
        ($sql:literal $(, $arg:expr)* $(,)?) => {{
            let sql = format!($sql);
            Spi::run_with_args(&sql, &[$(($arg).into()),*])
                .unwrap_or_else(|e| panic!("{sql}: {e}"))
        }};
    }

    /// As `sql!`, but returns the first column of the first row, of the type given first, which must
    /// not be NULL: `sql1!(i64, "SELECT count(*) FROM wasmer.instances")`.
    macro_rules! sql1 {
        ($type:ty, $sql:literal $(, $arg:expr)* $(,)?) => {{
            let sql = format!($sql);
            match Spi::get_one_with_args::<$type>(&sql, &[$(($arg).into()),*]) {
                Ok(Some(value)) => value,
                Ok(None) => panic!("{sql}: returned NULL"),
                Err(e) => panic!("{sql}: {e}"),
            }
        }};
    }

    /// As `sql1!`, but returns the first two columns, of the two types given first, neither of
    /// which may be NULL: `sql2!(i32, i64, "SELECT r0, r1 FROM mv.pair()")`.
    macro_rules! sql2 {
        ($a:ty, $b:ty, $sql:literal $(, $arg:expr)* $(,)?) => {{
            let sql = format!($sql);
            match Spi::get_two_with_args::<$a, $b>(&sql, &[$(($arg).into()),*]) {
                Ok((Some(a), Some(b))) => (a, b),
                Ok(_) => panic!("{sql}: returned NULL"),
                Err(e) => panic!("{sql}: {e}"),
            }
        }};
    }

    /// Asserts that the statement returns `expected`, read as the type of `expected`:
    /// `sql_assert_eq!("SELECT 1", 1)`, an integer literal being an `i32` unless suffixed, as in
    /// `sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64)`. A tuple of two reads the
    /// first two columns, as `sql2!`: `sql_assert_eq!("SELECT 1, 2::int8", (1, 2i64))`. Takes no
    /// arguments to bind; an optional message after `expected` is a `format!` string, as for
    /// `assert_eq!`. A failure names the SQL.
    macro_rules! sql_assert_eq {
        ($sql:literal, ($a:expr, $b:expr) $(, $($message:tt)+)?) => {{
            let context = format!($sql) $(+ ": " + &format!($($message)+))?;
            let (a, b) = (&$a, &$b);
            let (value_a, value_b) = sql2!(_, _, $sql);
            assert_eq!(
                (&of_type(value_a, a), &of_type(value_b, b)),
                (a, b),
                "{context}"
            );
        }};
        ($sql:literal, $expected:expr $(, $($message:tt)+)?) => {{
            let context = format!($sql) $(+ ": " + &format!($($message)+))?;
            let expected = &$expected;
            assert_eq!(&of_type(sql1!(_, $sql), expected), expected, "{context}");
        }};
    }

    /// Returns `value`, which `sql_assert_eq!` reads as the type of what it is compared with.
    fn of_type<T>(value: T, _: &T) -> T {
        value
    }

    /// Asserts that the statement returns true, as `sql1!(bool, …)`: `sql_assert!("SELECT true")`.
    /// Takes no arguments to bind; an optional message after the SQL is a `format!` string, as for
    /// `assert!`. A failure names the SQL.
    macro_rules! sql_assert {
        ($sql:literal $(, $($message:tt)+)?) => {{
            let context = format!($sql) $(+ ": " + &format!($($message)+))?;
            assert!(sql1!(bool, $sql), "{context}");
        }};
    }

    /// Creates schema `namespace` (a plain lowercase name) and loads `wat` into it. Returns the
    /// instance id as text, as error messages print it.
    fn load(wat: &str, namespace: &str) -> String {
        sql!("CREATE SCHEMA {namespace}");
        sql1!(
            String,
            "SELECT wasmer.new_instance(tests.wat2wasm($1), $2)::text",
            wat,
            namespace
        )
    }

    /// Runs `f` in a subtransaction, as a PL/pgSQL exception block runs its body: returns what `f`
    /// returns, or the ERROR or panic it raised. The subtransaction is kept if `f` returns and
    /// rolled back if it raises, which undoes what `f` did, as it would be for a caller, and what
    /// an ERROR leaves to the rollback: the `SET` clause of a function that raised stays in effect
    /// without it. `PgTryBuilder` alone catches, but rolls back nothing.
    ///
    /// pgrx has no such function: its `#[pg_bench]` builds the same one into the code it generates.
    #[expect(
        clippy::result_large_err,
        reason = "pgrx's own catch handlers take a CaughtError by value"
    )]
    fn in_subtransaction<R>(f: impl FnOnce() -> R + UnwindSafe) -> Result<R, CaughtError> {
        // SAFETY: plain reads of the backend's current memory context and resource owner.
        let (context, owner) =
            unsafe { (pg_sys::CurrentMemoryContext, pg_sys::CurrentResourceOwner) };
        // SAFETY: a test runs inside a transaction, in which a subtransaction can begin. It makes
        // its own memory context current; `f` runs in the caller's, as PL/pgSQL does.
        unsafe {
            pg_sys::BeginInternalSubTransaction(std::ptr::null());
            pg_sys::MemoryContextSwitchTo(context);
        }
        // `f` must be `UnwindSafe`, as with `catch_unwind`: the rollback undoes what `f` left in
        // Postgres, not what it left in Rust. A caller whose closure captures state a panic can
        // leave half-changed wraps it in `AssertUnwindSafe` to say that state is not used after.
        let result = PgTryBuilder::new(|| Ok(f())).catch_others(Err).execute();
        // SAFETY: ends the subtransaction begun above. By now pgrx has copied the ERROR, if any,
        // and flushed Postgres' error state, the order PL/pgSQL rolls back in. Ending it makes
        // the parent's context and resource owner current, so both are put back as they were.
        unsafe {
            if result.is_ok() {
                pg_sys::ReleaseCurrentSubTransaction();
            } else {
                pg_sys::MemoryContextSwitchTo(context);
                pg_sys::RollbackAndReleaseCurrentSubTransaction();
            }
            pg_sys::MemoryContextSwitchTo(context);
            pg_sys::CurrentResourceOwner = owner;
        }
        result
    }

    /// The report of an ERROR or a panic, whichever was caught.
    fn report_of(cause: &CaughtError) -> &ErrorReportWithLevel {
        match cause {
            CaughtError::PostgresError(report)
            | CaughtError::ErrorReport(report)
            | CaughtError::RustPanic {
                ereport: report, ..
            } => report,
        }
    }

    /// Runs `sql` in a subtransaction and returns the primary message of the ERROR it raises. A
    /// statement that succeeds fails the test with the SQL.
    fn error_of(sql: &str) -> String {
        match in_subtransaction(|| Spi::run(sql).unwrap()) {
            Ok(()) => panic!("{sql}: no error"),
            Err(cause) => report_of(&cause).message().to_owned(),
        }
    }

    /// Asserts that `sql` raises `insufficient_privilege`. It runs in a subtransaction, so
    /// whatever it did before is undone, as it would be for a caller.
    fn refused(sql: &str) {
        match in_subtransaction(|| Spi::run(sql).unwrap()) {
            Ok(()) => panic!("{sql}: not refused"),
            Err(cause) => {
                let report = report_of(&cause);
                assert_eq!(
                    report.sql_error_code(),
                    PgSqlErrorCode::ERRCODE_INSUFFICIENT_PRIVILEGE,
                    "{sql}: {}",
                    report.message()
                );
            }
        }
    }

    /// The rows of the temporary table `log` that a test created, in order: `1,2,3`.
    fn logged() -> String {
        sql1!(
            String,
            "SELECT coalesce(string_agg(n::text, ',' ORDER BY n), '') FROM log"
        )
    }

    /// The number of advisory locks this backend holds.
    fn advisory_locks() -> i64 {
        sql1!(
            i64,
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND pid = pg_backend_pid()"
        )
    }

    /// The transaction nest level, memory context and resource owner of the backend: what
    /// `in_subtransaction` must leave as it found it.
    fn backend_state() -> (i32, pg_sys::MemoryContext, pg_sys::ResourceOwner) {
        // SAFETY: a plain call and plain reads of the backend's transaction state.
        unsafe {
            (
                pg_sys::GetCurrentTransactionNestLevel(),
                pg_sys::CurrentMemoryContext,
                pg_sys::CurrentResourceOwner,
            )
        }
    }

    /// `in_subtransaction` runs `f` one level down, in the caller's memory context but with the
    /// subtransaction's resource owner, keeps what `f` did and returns what it returns.
    #[pg_test]
    fn in_subtransaction_keeps_what_returns() {
        sql!("CREATE TEMP TABLE log (n int)");
        let (level, context, owner) = backend_state();
        let result = in_subtransaction(|| {
            let (inner_level, inner_context, inner_owner) = backend_state();
            assert_eq!(inner_level, level + 1);
            assert_eq!(inner_context, context);
            assert_ne!(inner_owner, owner);
            sql!("INSERT INTO log VALUES (1)");
            sql!("SELECT pg_advisory_xact_lock(1)");
            sql!("SET LOCAL work_mem = '1234kB'");
            42
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(backend_state(), (level, context, owner));
        assert_eq!(logged(), "1");
        assert_eq!(advisory_locks(), 1);
        sql_assert_eq!("SELECT current_setting('work_mem')", "1234kB");
    }

    /// `in_subtransaction` catches an ERROR raised by Postgres, one raised by pgrx and a Rust panic
    /// alike, and rolls back what `f` did before it: its rows, its locks and its settings.
    #[pg_test]
    fn in_subtransaction_rolls_back_what_raises() {
        sql!("CREATE TEMP TABLE log (n int)");
        let work_mem = sql1!(String, "SELECT current_setting('work_mem')");
        let state = backend_state();
        /// What raises, whether it caught the kind of error it raises, and its message.
        type Raiser = (fn(), fn(&CaughtError) -> bool, &'static str);
        let raisers: [Raiser; 3] = [
            (
                || Spi::run("SELECT 1/0").unwrap(),
                |cause| matches!(cause, CaughtError::PostgresError(_)),
                "division by zero",
            ),
            (
                || error!("raised by pgrx"),
                |cause| matches!(cause, CaughtError::ErrorReport(_)),
                "raised by pgrx",
            ),
            (
                || panic!("a Rust panic"),
                |cause| matches!(cause, CaughtError::RustPanic { .. }),
                "a Rust panic",
            ),
        ];
        // Twice round, more ERRORs than the five Postgres' error data stack holds: each one caught
        // must have left it.
        for (raise, is_kind, message) in raisers.iter().chain(&raisers) {
            let cause = in_subtransaction(|| {
                sql!("INSERT INTO log VALUES (1)");
                sql!("SELECT pg_advisory_xact_lock(1)");
                sql!("SET LOCAL work_mem = '1234kB'");
                raise();
            })
            .expect_err(message);
            assert!(is_kind(&cause), "{message}: {cause:?}");
            assert_eq!(report_of(&cause).message(), *message);
            assert_eq!(backend_state(), state, "{message}");
            assert_eq!(logged(), "", "{message}");
            assert_eq!(advisory_locks(), 0, "{message}");
            sql_assert_eq!("SELECT current_setting('work_mem')", work_mem, "{message}");
        }
    }

    /// A subtransaction in another one: the inner one rolls back alone while the outer one goes
    /// on, and rolling back the outer one undoes the inner one it kept.
    #[pg_test]
    fn in_subtransaction_nests() {
        sql!("CREATE TEMP TABLE log (n int)");
        let state = backend_state();
        let outer = in_subtransaction(|| {
            sql!("INSERT INTO log VALUES (1)");
            let inner = in_subtransaction(|| {
                sql!("INSERT INTO log VALUES (2)");
                error!("inner");
            });
            assert_eq!(report_of(&inner.unwrap_err()).message(), "inner");
            sql!("INSERT INTO log VALUES (3)");
            logged()
        });
        assert_eq!(outer.unwrap(), "1,3");
        assert_eq!(logged(), "1,3");
        assert_eq!(backend_state(), state);

        let outer = in_subtransaction(|| {
            sql!("INSERT INTO log VALUES (4)");
            in_subtransaction(|| sql!("INSERT INTO log VALUES (5)")).unwrap();
            assert_eq!(logged(), "1,3,4,5");
            error!("outer");
        });
        assert_eq!(report_of(&outer.unwrap_err()).message(), "outer");
        assert_eq!(logged(), "1,3");
        assert_eq!(backend_state(), state);
    }

    /// Subtransactions nested 200 deep, each writing a row, past the 64 subtransaction XIDs a
    /// backend caches: all of them are kept when every level returns, and all of them are rolled
    /// back when an ERROR at the bottom is rethrown up through every level.
    #[pg_test]
    fn in_subtransaction_nests_deeply() {
        const DEPTH: i32 = 200;

        /// Opens subtransaction `level`, which logs `level` and opens the next one, down to
        /// `DEPTH`, which runs `bottom`. An ERROR in a level below is raised again.
        #[expect(
            clippy::result_large_err,
            reason = "it returns what in_subtransaction returns"
        )]
        fn nest(level: i32, bottom: fn()) -> Result<(), CaughtError> {
            let (outer, _, _) = backend_state();
            in_subtransaction(move || {
                assert_eq!(backend_state().0, outer + 1);
                sql!("INSERT INTO log VALUES ($1)", level);
                if level == DEPTH {
                    bottom();
                } else if let Err(cause) = nest(level + 1, bottom) {
                    cause.rethrow();
                }
            })
        }

        sql!("CREATE TEMP TABLE log (n int)");
        let state = backend_state();
        let summary = || {
            sql1!(
                String,
                "SELECT format('%s %s %s', count(*), min(n), max(n)) FROM log"
            )
        };
        nest(1, || {}).unwrap();
        assert_eq!(summary(), format!("{DEPTH} 1 {DEPTH}"));
        assert_eq!(backend_state(), state);

        let cause = nest(1, || Spi::run("SELECT 1/0").unwrap()).unwrap_err();
        let report = report_of(&cause);
        assert_eq!(
            report.sql_error_code(),
            PgSqlErrorCode::ERRCODE_DIVISION_BY_ZERO
        );
        assert_eq!(report.message(), "division by zero");
        assert_eq!(summary(), format!("{DEPTH} 1 {DEPTH}"));
        assert_eq!(backend_state(), state);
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
        sql!("CREATE SCHEMA test");
        sql!("SELECT wasmer.new_instance($1, 'test')", TESTS_WASM);
        sql_assert_eq!("SELECT test.sum(1, 2)", 3);
        sql_assert_eq!("SELECT test.arity_0()", 42);
        sql_assert_eq!("SELECT test.i64_i64(7)", 7i64);
        sql_assert_eq!("SELECT pg_typeof(test.void())::text", "void");
        sql_assert!("SELECT to_regproc('test.f32_f32') IS NULL");
        sql_assert!(
            "SELECT bool_and(proisstrict) FROM pg_proc WHERE pronamespace = 'test'::regnamespace"
        );
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 1i64);
        // Instance ids are uuids everywhere.
        assert_eq!(
            sql1!(
                String,
                "SELECT format('%s %s %s', \
                   pg_typeof(wasmer.new_instance($1, 'test')), \
                   (SELECT pg_typeof(id) FROM wasmer.instances), \
                   (SELECT DISTINCT pg_typeof(instance_id) FROM wasmer.exported_functions))",
                TESTS_WASM
            ),
            "uuid uuid uuid"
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
        sql_assert_eq!(
            "SELECT count(*) FROM pg_proc WHERE pronamespace = 'unsup'::regnamespace",
            1i64
        );
        sql_assert_eq!("SELECT unsup.ok(1, 2)", 2i64);
        sql_assert_eq!(
            "SELECT string_agg(format('%s %s %s', name, inputs, outputs), '; ' ORDER BY name) \
             FROM wasmer.exported_functions",
            "f32_param {int4,NULL} {}; f64_result {} {NULL}; ok {int4,int8} {int8}; \
             ref {} {NULL}; vec {NULL} {}"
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
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64);
        sql!(r#"CREATE SCHEMA "MyNs""#);
        for _ in 0..2 {
            sql!("SELECT wasmer.new_instance($1, 'MyNs')", TESTS_WASM);
        }
        sql_assert_eq!(r#"SELECT "MyNs".sum(1, 2)"#, 3);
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
            sql_assert_eq!("SELECT trap.div(42, 2)", 21);
        }
        sum_still_works();
    }

    /// A SIGFPE raised outside wasm code is not wasmer's: it must be forwarded to Postgres.
    #[pg_test(error = "floating-point exception")]
    fn sigfpe_reaches_postgres() {
        sql!("SELECT tests.raise_sigfpe()");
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
        sql_assert_eq!("SELECT params.fits({arguments})", 100);
        sql_assert!("SELECT to_regproc('params.too_many') IS NULL");
    }

    #[pg_test]
    fn many_parameters() {
        load(
            r#"(module (func (export "last") (param i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i32 i64) (result i64) local.get 11))"#,
            "wide",
        );
        sql_assert_eq!("SELECT wide.last(1,2,3,4,5,6,7,8,9,10,11,12)", 12i64);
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
        sql_assert_eq!("SELECT cancel.spin(10)", 10i64);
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
        sql_assert_eq!("SELECT r0, r1 FROM mv.pair()", (1, 2i64));
        sql_assert_eq!(
            "SELECT format('%s %s', pg_typeof(r0), pg_typeof(r1)) FROM mv.pair()",
            "integer bigint"
        );
        sql_assert_eq!("SELECT r0, r1 FROM mv.divmod(17, 5)", (3, 2));
        sql_assert!("SELECT r0 IS NULL AND r1 IS NULL FROM mv.divmod(17, NULL)");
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
        sql!("SELECT nul.bump(NULL)");
        sql_assert!("SELECT nul.add(1, NULL) IS NULL");
        sql_assert_eq!("SELECT nul.calls()", 0);
        sql!("SELECT nul.bump(0)");
        sql_assert_eq!("SELECT nul.add(1, 2)", 3);
        sql_assert_eq!("SELECT nul.calls()", 2);
    }

    /// `USAGE` on schema `wasmer` is all a role needs to load modules, call the generated
    /// functions and read the views.
    #[pg_test]
    fn usage_on_the_schema_is_enough() {
        sql!("CREATE ROLE wasmer_user");
        sql!("GRANT USAGE ON SCHEMA wasmer, tests TO wasmer_user");
        sql!("CREATE SCHEMA mine AUTHORIZATION wasmer_user");
        sql!("SET LOCAL ROLE wasmer_user");
        sql!(
            r#"SELECT wasmer.new_instance(tests.wat2wasm('(module (func (export "one") (result i32) i32.const 1))'), 'mine')"#
        );
        sql_assert_eq!("SELECT mine.one()", 1);
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 1i64);
        sql_assert_eq!("SELECT count(*) FROM wasmer.exported_functions", 1i64);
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
        sql_assert_eq!("SELECT lazy.bump()", 1);
        sql_assert_eq!("SELECT lazy.bump()", 2);
        sql_assert_eq!(
            "SELECT format('%s %s', id, size > 0) FROM wasmer.modules",
            format!("{id} t")
        );

        sql!("SELECT tests.forget_instances()");
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64);
        sql_assert_eq!("SELECT lazy.bump()", 1);
        sql_assert_eq!("SELECT id::text FROM wasmer.instances", id);

        // Loading the same module into another namespace keeps the one row.
        sql!("CREATE SCHEMA lazier");
        sql!("SELECT wasmer.new_instance(module, 'lazier') FROM wasmer._modules");
        sql_assert_eq!("SELECT count(*) FROM wasmer.modules", 1i64);
    }

    /// Only the extension touches `wasmer._modules`. A role with `USAGE` registers modules and gets
    /// them loaded in a new connection, but cannot read or change the table. The
    /// load runs as the table's owner, so a hostile `search_path` must not reach it: here a
    /// `uuid = uuid` operator that comes before the built-in one.
    #[pg_test]
    fn registered_modules_are_private() {
        sql!("CREATE ROLE wasmer_user");
        sql!("GRANT USAGE ON SCHEMA wasmer, tests TO wasmer_user");
        sql!("CREATE SCHEMA mine AUTHORIZATION wasmer_user");
        sql!("CREATE SCHEMA hostile");
        sql!(
            "CREATE FUNCTION hostile.uuid_eq(uuid, uuid) RETURNS bool LANGUAGE plpgsql \
             AS $$ BEGIN RAISE EXCEPTION 'hijacked as %', current_user; END $$"
        );
        sql!(
            "CREATE OPERATOR hostile.= (LEFTARG = uuid, RIGHTARG = uuid, FUNCTION = hostile.uuid_eq)"
        );
        sql!("GRANT USAGE ON SCHEMA hostile TO wasmer_user");

        sql!("SET LOCAL ROLE wasmer_user");
        sql!(
            r#"SELECT wasmer.new_instance(tests.wat2wasm('(module (func (export "one") (result i32) i32.const 1))'), 'mine')"#
        );
        let id = sql1!(String, "SELECT id::text FROM wasmer.modules");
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
        sql_assert_eq!("SELECT id::text FROM wasmer.modules", id);

        sql!("SET LOCAL search_path = hostile, pg_catalog");
        sql!("SELECT tests.forget_instances()");
        sql_assert_eq!("SELECT mine.one()", 1);
        sql_assert_eq!("SELECT current_user::pg_catalog.text", "wasmer_user");
    }

    /// The bytes of a registered module must hash to its id, or they are never run; an id that was
    /// never registered is not found, as before.
    #[pg_test]
    fn registered_module_must_match_its_id() {
        let id = load(
            r#"(module (func (export "one") (result i32) i32.const 1))"#,
            "tampered",
        );
        sql!(
            r#"UPDATE wasmer._modules SET module = tests.wat2wasm('(module (func (export "one") (result i32) i32.const 2))')"#
        );
        sql!("SELECT tests.forget_instances()");
        assert_eq!(
            error_of("SELECT tampered.one()"),
            format!("The module registered for instance `{id}` does not match its ID.")
        );
        sql!("DELETE FROM wasmer._modules");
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
        sql!("CREATE SCHEMA hostile");
        sql!("CREATE FUNCTION hostile.cardinality(text[]) RETURNS int4 LANGUAGE sql AS 'SELECT 0'");
        sql!("CREATE DOMAIN hostile.int4 AS pg_catalog.int4 CHECK (VALUE < 0)");
        sql!("CREATE DOMAIN hostile.int8 AS pg_catalog.int8 CHECK (VALUE < 0)");
        sql!("SET LOCAL search_path = hostile, pg_catalog");
        load(
            r#"(module (func (export "sum") (param i32 i64) (result i64)
                         local.get 0 i64.extend_i32_s local.get 1 i64.add)
                       (func (export "pair") (param i32) (result i32 i64)
                         local.get 0 local.get 0 i64.extend_i32_s))"#,
            "safe",
        );
        sql_assert_eq!(
            "SELECT pg_catalog.pg_get_function_arguments('safe.sum'::pg_catalog.regproc)",
            "integer, bigint"
        );
        sql_assert_eq!("SELECT safe.sum(1, 2::pg_catalog.int8)", 3i64);
        sql_assert_eq!("SELECT r0, r1 FROM safe.pair(5)", (5, 5i64));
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
        sql_assert_eq!("SELECT r2 FROM outs.fits({arguments})", 97);
        sql_assert!("SELECT to_regproc('outs.too_many') IS NULL");
    }

    /// An export name is arbitrary text chosen by whoever built the module. It must reach the
    /// generated function as data only, whatever quoting characters it contains. The last one
    /// fits in 63 bytes, so that it reaches `CREATE FUNCTION` instead of being skipped.
    #[pg_test]
    fn export_name_cannot_inject_sql() {
        load(
            r#"(module
                 (func (export "a$F$b") (result i32) i32.const 5)
                 (func (export "q'$$\\") (result i32) i32.const 6)
                 (func (export "x$F$ SET check_function_bodies=off; CREATE TABLE injected(); --")
                   (result i32) i32.const 7))"#,
            "inj",
        );
        sql_assert_eq!(r#"SELECT inj."a$F$b"()"#, 5);
        sql_assert_eq!(r#"SELECT inj."q'$$\"()"#, 6);
        sql_assert!("SELECT to_regclass('injected') IS NULL");
        sql_assert_eq!(
            "SELECT count(*) FROM pg_proc WHERE pronamespace = 'inj'::regnamespace",
            3i64
        );
    }

    /// An export whose name Postgres cannot keep as a function name, empty or longer than
    /// `max_identifier_length` bytes, is listed but gets no function. Postgres would cut a long
    /// name, so two exports with the same first 63 bytes would become one function. The other
    /// exports still get theirs, and a name of exactly 63 bytes, multi-byte characters
    /// included, is kept whole.
    #[pg_test]
    fn names_postgres_cannot_keep_get_no_function() {
        let kept = format!("{}é", "a".repeat(61));
        let cut = "b".repeat(63);
        load(
            &format!(
                r#"(module (func (export "") (result i32) i32.const 1)
                           (func (export "{kept}") (result i32) i32.const 2)
                           (func (export "{cut}x") (result i32) i32.const 3)
                           (func (export "{cut}y") (result i32) i32.const 4)
                           (func (export "ok") (result i32) i32.const 5))"#
            ),
            "names",
        );
        sql_assert_eq!(
            "SELECT string_agg(proname, ',' ORDER BY proname) \
             FROM pg_proc WHERE pronamespace = 'names'::regnamespace",
            format!("{kept},ok")
        );
        sql_assert_eq!(r#"SELECT names."{kept}"()"#, 2);
        sql_assert_eq!("SELECT names.ok()", 5);
        sql_assert_eq!("SELECT count(*) FROM wasmer.exported_functions", 5i64);
    }

    /// A module that cannot be loaded is an ERROR with a SQLSTATE that says which step failed, and
    /// it leaves no instance behind.
    #[pg_test]
    fn failed_load_raises() {
        sql!("CREATE SCHEMA failed");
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
            sql!(
                "DO $$ BEGIN PERFORM wasmer.new_instance({module}, 'failed'); \
                 EXCEPTION WHEN {sqlstate} THEN NULL; END $$"
            );
        }
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64);
        sql_assert_eq!("SELECT count(*) FROM wasmer.modules", 0i64);
    }

    /// `wasmer.remove_module` unregisters a module and drops the functions generated for it, in
    /// every schema, and nothing else: not a function of the user's, even one that calls the
    /// module as the generated ones do, nor one that another module has since replaced, nor a
    /// procedure tagged with the module's id. The tag is what counts: a function tagged by hand
    /// goes, and a generated one whose tag was reset stays. It unloads the instance from this
    /// connection.
    #[pg_test]
    fn remove_module_drops_its_functions() {
        let module = r#"(module (func (export "one") (result i32) i32.const 1)
                                (func (export "add") (param i32 i64) (result i64)
                                  local.get 0 i64.extend_i32_s local.get 1 i64.add)
                                (func (export "pair") (result i32 i32) i32.const 1 i32.const 2)
                                (func (export "nothing")))"#;
        let id = load(module, "rm");
        sql!("CREATE FUNCTION rm.mine() RETURNS int LANGUAGE sql AS 'SELECT 7'");
        sql!(
            "CREATE FUNCTION rm.wrapper() RETURNS int8 LANGUAGE plpgsql AS $$ BEGIN \
             RETURN wasmer._invoke_function_oneret('{id}'::pg_catalog.uuid, 'one', ARRAY[]::pg_catalog.int8[]); \
             END $$"
        );
        sql!("CREATE PROCEDURE rm.routine() LANGUAGE sql SET wasmer.module = '{id}' AS 'SELECT 1'");
        // The tag decides, whatever the function does: one tagged by hand goes, an untagged one of
        // the module's stays.
        sql!(
            "CREATE FUNCTION rm.by_hand() RETURNS int LANGUAGE sql SET wasmer.module = '{id}' AS 'SELECT 1'"
        );
        sql!("ALTER FUNCTION rm.nothing() RESET wasmer.module");
        // Another module whose `one` replaces this module's.
        let other = load(
            r#"(module (func (export "one") (result i32) i32.const 11)
                       (func (export "two") (result i32) i32.const 2))"#,
            "rm_other",
        );
        sql!(
            "SELECT wasmer.new_instance(module, 'rm') FROM wasmer._modules WHERE id = $1::uuid",
            other.as_str()
        );
        // This module once more, in a second namespace.
        sql!("CREATE SCHEMA rm_too");
        sql!(
            "SELECT wasmer.new_instance(tests.wat2wasm($1), 'rm_too')",
            module
        );
        let functions = |namespace: &str| {
            sql1!(
                String,
                "SELECT coalesce(string_agg(proname, ',' ORDER BY proname), '') \
                 FROM pg_proc WHERE pronamespace = $1::regnamespace",
                namespace
            )
        };
        let remove = |id: &str| sql1!(bool, "SELECT wasmer.remove_module($1::uuid)", id);
        assert_eq!(
            functions("rm"),
            "add,by_hand,mine,nothing,one,pair,routine,two,wrapper"
        );
        assert_eq!(functions("rm_too"), "add,nothing,one,pair");

        assert!(remove(&id));
        assert_eq!(functions("rm"), "mine,nothing,one,routine,two,wrapper");
        assert_eq!(functions("rm_too"), "");
        sql_assert_eq!("SELECT rm.one()", 11);
        sql_assert_eq!(
            "SELECT string_agg(id::text, ',' ORDER BY id) FROM wasmer.instances",
            other
        );
        sql_assert_eq!(
            "SELECT string_agg(id::text, ',') FROM wasmer.modules",
            other
        );
        assert!(!remove(&id));

        assert!(remove(&other));
        assert_eq!(functions("rm"), "mine,nothing,routine,wrapper");
        assert_eq!(functions("rm_other"), "");
        sql_assert_eq!("SELECT count(*) FROM wasmer.modules", 0i64);
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64);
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
            sql!("CREATE ROLE {owner}");
            sql!("GRANT USAGE ON SCHEMA wasmer, tests TO {owner}");
            sql!("CREATE SCHEMA {owner} AUTHORIZATION {owner}");
            sql!("SET LOCAL ROLE {owner}");
            sql!(
                "SELECT wasmer.new_instance(tests.wat2wasm($1), current_user)",
                wat
            );
            sql!("RESET ROLE");
        }
        let id = sql1!(String, "SELECT id::text FROM wasmer.modules");
        let remove = format!("wasmer.remove_module('{id}')");
        let registered = || sql1!(i64, "SELECT count(*) FROM wasmer.modules");

        for me in ["wasmer_alice", "wasmer_bob"] {
            sql!("SET LOCAL ROLE {me}");
            refused(&format!("SELECT {remove}"));
            sql!("RESET ROLE");
            assert_eq!(registered(), 1);
            sql_assert_eq!("SELECT wasmer_alice.one() + wasmer_bob.one()", 2);
        }

        sql!("SET LOCAL ROLE wasmer_bob");
        sql!("DROP FUNCTION wasmer_bob.one()");
        sql!("SET LOCAL ROLE wasmer_alice");
        sql_assert!("SELECT {remove}");
        assert_eq!(registered(), 0);
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 0i64);
        sql_assert!("SELECT to_regproc('wasmer_alice.one') IS NULL");
    }

    /// `wasmer._remove_module`, the second half of `wasmer.remove_module`, is callable on its own,
    /// but refuses while a function tagged with the module remains, whoever owns it, and even
    /// with a `search_path` whose `text = text` says no to everything. A tagged procedure does not
    /// count, as `wasmer.remove_module` leaves it.
    #[pg_test]
    fn unregistering_needs_the_functions_gone() {
        // Bytes no other test loads: tests run concurrently, and one that registers the same
        // module waits for this one's row in wasmer._modules, while this one waits for its GRANT.
        let id = load(
            r#"(module (func (export "kept") (result i32) i32.const 41))"#,
            "kept",
        );
        sql!(
            "CREATE PROCEDURE kept.routine() LANGUAGE sql SET wasmer.module = '{id}' AS 'SELECT 1'"
        );
        sql!("CREATE ROLE wasmer_other");
        sql!("GRANT USAGE ON SCHEMA wasmer TO wasmer_other");
        sql!("CREATE SCHEMA hostile");
        sql!(
            "CREATE FUNCTION hostile.text_eq(text, text) RETURNS bool LANGUAGE sql AS 'SELECT false'"
        );
        sql!(
            "CREATE OPERATOR hostile.= (LEFTARG = text, RIGHTARG = text, FUNCTION = hostile.text_eq)"
        );
        sql!("GRANT USAGE ON SCHEMA hostile TO wasmer_other");
        let unregister = format!("SELECT wasmer._remove_module('{id}')");

        sql!("SET LOCAL ROLE wasmer_other");
        for search_path in ["pg_catalog", "hostile, pg_catalog"] {
            sql!("SET LOCAL search_path = {search_path}");
            assert_eq!(
                error_of(&unregister),
                format!(
                    "cannot unregister the module of instance `{id}`: functions tagged with it remain"
                ),
                "{search_path}"
            );
        }
        sql!("RESET search_path");
        sql!("RESET ROLE");
        sql_assert_eq!("SELECT count(*) FROM wasmer.modules", 1i64);
        sql_assert_eq!("SELECT kept.kept()", 41);

        sql!("DROP FUNCTION kept.kept()");
        sql!("SET LOCAL ROLE wasmer_other");
        sql_assert!("{unregister}");
        sql!("RESET ROLE");
        sql_assert_eq!("SELECT count(*) FROM wasmer.modules", 0i64);
    }

    /// A generated function carries its module's id as `SET wasmer.module`, in the one form that
    /// `wasmer.remove_module` matches. The prefix `wasmer.` is reserved: a setting the extension
    /// does not declare is refused, so a misspelt tag is too.
    #[pg_test]
    fn generated_functions_carry_their_module() {
        let id = load(
            r#"(module (func (export "one") (result i32) i32.const 1))"#,
            "tagged",
        );
        sql_assert_eq!(
            "SELECT proconfig FROM pg_proc WHERE oid = 'tagged.one'::regproc",
            vec![format!("wasmer.module={id}")]
        );
        for sql in [
            "SET wasmer.modlue = 'x'".to_owned(),
            format!(
                "CREATE FUNCTION tagged.two() RETURNS int LANGUAGE sql \
                 SET wasmer.modlue = '{id}' AS 'SELECT 2'"
            ),
            format!("ALTER FUNCTION tagged.one() SET wasmer.modlue = '{id}'"),
        ] {
            assert_eq!(
                error_of(&sql),
                "invalid configuration parameter name \"wasmer.modlue\"",
                "{sql}"
            );
        }
        for value in ["", "x", &id.to_uppercase(), &id.replace('-', "")] {
            for sql in [
                format!("SET wasmer.module = '{value}'"),
                format!("ALTER FUNCTION tagged.one() SET wasmer.module = '{value}'"),
            ] {
                assert_eq!(
                    error_of(&sql),
                    format!("invalid value for parameter \"wasmer.module\": \"{value}\""),
                    "{sql}"
                );
            }
        }
    }

    #[pg_test]
    fn same_bytes_keep_one_row() {
        let first = runtime::new_instance(TESTS_WASM);
        assert_eq!(first, runtime::new_instance(TESTS_WASM));
        sql_assert_eq!("SELECT count(*) FROM wasmer.instances", 1i64);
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

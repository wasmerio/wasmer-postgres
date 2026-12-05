use pgrx::prelude::*;

mod catalog;
mod runtime;
mod sql;

pg_module_magic!(name, version);

#[cfg(any(test, feature = "pg_test"))]
#[pg_schema]
mod tests {
    use pgrx::prelude::*;

    use crate::runtime;

    const TESTS_WASM: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wasm/tests.wasm");

    #[pg_test]
    fn runtime_sum() {
        let id = runtime::new_instance(TESTS_WASM).expect("tests.wasm loads");
        assert_eq!(runtime::invoke_function(&id, "sum", &[1, 2]), Some(3));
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

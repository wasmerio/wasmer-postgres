use pgrx::prelude::*;

// Unqualified on purpose: in the non-test build nothing else uses the prelude glob, and
// `-D warnings` would flag it as unused. The glob must stay: `#[pg_schema]` on `mod tests`
// resolves through it in the `pg_test` build.
pg_module_magic!(name, version);

/// Required by `cargo pgrx test`; must stay at the crate root.
#[cfg(test)]
pub mod pg_test {
    pub fn setup(_options: Vec<&str>) {}

    #[must_use]
    pub fn postgresql_conf_options() -> Vec<&'static str> {
        vec![]
    }
}

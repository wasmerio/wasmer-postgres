host := "localhost"
port := "5432"
database := "postgres"
pg := "pg18"

# Build a release package of the `wasmer` extension under `target/release/`.
build:
	cargo pgrx package

# Install the extension into the Postgres that `pg_config` belongs to (pass `--sudo` for a system-wide Postgres).
install *ARGS:
	cargo pgrx install --release {{ARGS}}

# Start the pgrx development cluster and open `psql` in it.
run:
	cargo pgrx run {{pg}}

# Create the extension in an existing database, after `just install`.
activate:
	psql -h {{host}} -p {{port}} -d {{database}} -c 'CREATE EXTENSION wasmer;'

# Run the Rust-level tests, then the SQL regression tests (in sequence: both install into the same Postgres).
test:
	cargo pgrx test {{pg}}
	cargo pgrx regress {{pg}} --features pg_test

# Run the pre-commit lints (rustfmt, clippy, sqlfluff) on every file.
lint:
	.githooks/pre-commit --all

# Make git run `.githooks/pre-commit` before each commit.
hooks:
	git config core.hooksPath .githooks

# Local Variables:
# mode: makefile
# End:

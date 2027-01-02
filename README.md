# <img height="48" src="https://wasmer.io/images/icons/favicon-96x96.png" alt="Wasmer logo" valign="middle"> Wasmer Postgres [![Wasmer Slack Channel](https://img.shields.io/static/v1?label=chat&message=on%20Slack&color=green)](https://slack.wasmer.io)


A complete and mature WebAssembly runtime for Postgres based on [Wasmer](https://wasmer.io).
It's an original way to extend your favorite database capabilities.

Features:

  * **Easy to use**: The `wasmer` API mimics the standard WebAssembly API,
  * **Fast**: `wasmer` executes the WebAssembly modules as fast as
    possible, close to **native speed**,
  * **Safe**: All calls to WebAssembly will be fast, but more
    importantly, completely safe and sandboxed.

> Note: The project is still in heavy development. This is a
0.2.0 version. Some API are missing and are under implementation. But
it's fun to play with it.

> Coming from 0.1.0? The extension is now called `wasmer` (it was
`wasm`), everything it creates lives in the `wasmer` schema, and the
generated functions live in a schema named after the namespace. See
[`MIGRATING.md`](MIGRATING.md).

# Installation

The extension is written in Rust on top of [pgrx]. To build it you
need:

  * Rust 1.99.1 or later,
  * `cargo-pgrx` 0.20.1 (it must be the same version as the `pgrx`
    dependency in `Cargo.toml`),
  * the Postgres server headers and `clang` (see `pg_config
    --includedir-server`),
  * [`just`][just].

It looks like this:

```shell
$ # Install cargo-pgrx, and tell it which Postgres to build against (once).
$ cargo install --locked cargo-pgrx --version 0.20.1
$ cargo pgrx init --pg18 $(which pg_config)

$ # Build the extension and install it in the Postgres tree
$ # (`just install --sudo` if the tree is not writable by you).
$ just install

$ # Create the extension in a database.
$ just host=$host port=$port database=$database activate
```

And you are ready to go! The last step is nothing more than `CREATE
EXTENSION wasmer`; there is no initialization function to call. It
creates the `wasmer` schema and puts every object of the extension in
it. `DROP EXTENSION wasmer` leaves that schema behind, empty.

Only roles with `USAGE` on the `wasmer` schema can use the extension,
and that includes calling the generated functions. At first that means
superusers only. `GRANT USAGE ON SCHEMA wasmer TO some_role` lets
`some_role` load any module it can send as `bytea`, run its code in
the backend, and create functions in every schema where it has
`CREATE`. The extension never reads files itself: reading a module
from the server's filesystem still needs the privileges of
`pg_read_binary_file`.

To hack on the extension, `cargo pgrx init --pg18 download` builds a
private Postgres, and `just run` starts it and opens a `psql` shell
where you can type `CREATE EXTENSION wasmer;`.

## Supported Postgres versions

Postgres 16, 17 and 18. `just install` builds for the Postgres whose
`pg_config` comes first in the `PATH`; for development, `just pg=pg17
run` and `just pg=pg17 test` select another version than 18.

Linux is tested in the continuous integration. macOS is supported on a
best-effort basis and is not tested in the continuous integration.
Windows is not supported.

[pgrx]: https://github.com/pgcentralfoundation/pgrx
[just]: https://github.com/casey/just/

# Usage & documentation

Consider the `examples/simple.rs` program:

```rust
#[no_mangle]
pub extern fn sum(x: i32, y: i32) -> i32 {
    x + y
}
```

Once compiled to WebAssembly, one obtains a similar WebAssembly binary
to `examples/simple.wasm` ([download it][download-simple-wasm]). To
use the `sum` exported function, first, create a new instance of the
WebAssembly module, and second, call the `sum` function.

To instantiate a WebAssembly module, the `wasmer.new_instance` function
must be used. It has two arguments:

  1. The WebAssembly module itself, as `bytea`, and
  2. A namespace: the schema that receives the exported functions in
     SQL. It must already exist; `wasmer.new_instance` raises an error
     before loading anything otherwise.

It returns the ID of the new instance, a `uuid`. A module that is not valid
WebAssembly, or that cannot be instantiated (because it needs imports,
or its start function traps), raises an error that says why.

The module is also registered in the database, so the generated
functions work in every connection: a connection that has not loaded
the module yet loads it on the first call to one of them, which then
takes the time of a compile. Registering is part of the transaction,
like the creation of the functions: if it rolls back, other connections
never see the module. `pg_dump` includes the registered modules, so the
functions keep working after a restore.

Each connection still runs its own instance of the module, with its
own memory and globals: state that a call leaves in the instance is
not shared between connections, and is lost when the connection ends.

The extension never reads files. A module that is on the database
server can be read with `pg_read_binary_file`, which by default only
superusers and members of `pg_read_server_files` may call for a path
outside the data directory. A client can also send the bytes as a
`bytea` query parameter.

For instance, calling
`wasmer.new_instance(pg_read_binary_file('/path/to/simple.wasm'), 'ns')`
will create the `ns.sum` function that is a direct call to the `sum`
exported function of the WebAssembly instance. Thus:

```sql
-- The schema that receives the exported functions.
CREATE SCHEMA ns;

-- New instance of the `simple.wasm` WebAssembly module.
SELECT wasmer.new_instance(pg_read_binary_file('/absolute/path/to/simple.wasm'), 'ns');

-- Call a WebAssembly exported function!
SELECT ns.sum(1, 2);

--  sum
-- -----
--    3
-- (1 row)
```

Isn't it awesome? Calling Rust from Postgres through WebAssembly!

Let's inspect a little bit further the `ns.sum` function:

```sql
\x
\df+ ns.sum
Schema              | ns
Name                | sum
Result data type    | integer
Argument data types | integer, integer
Type                | func
Volatility          | volatile
Parallel            | unsafe
Owner               | …
Security            | invoker
Leakproof?          | no
Access privileges   |
Language            | plpgsql
Internal name       |
Description         |
```

The Postgres `ns.sum` signature is `(integer, integer) -> integer`,
which maps the Rust `sum` signature `(i32, i32) -> i32`.

So far, only the WebAssembly types `i32` and `i64` are supported; they
respectively map to `integer` and `bigint` in Postgres. An exported
function that takes or returns another type (`f32`, `f64`, `v128` or a
reference) gets no SQL function: `wasmer.new_instance` skips it with a
`WARNING`. So does an export whose name is empty or longer than 63
bytes (`max_identifier_length`), which Postgres cannot keep as a
function name. All of them are still listed in
`wasmer.exported_functions`.

The generated functions are `STRICT`: when an argument is `NULL`, they
return `NULL` without calling the exported function.

An exported function that returns nothing becomes a function that
returns `void`. One that returns several values gets one `OUT`
parameter per value, named `r0`, `r1`, …, and returns a record: with
an export `divmod(i32, i32) -> (i32, i32)`, `SELECT r0, r1 FROM
ns.divmod(17, 5)` returns `3` and `2`. Postgres counts those `OUT`
parameters towards its limit of 100 arguments per function.

The namespace is used as is for the schema name, which is then quoted
like any identifier: with the namespace `MyNs`, the function is
`"MyNs".sum` and must be called with the double quotes. Lowercase
namespaces avoid that. The same goes for export names that are not
plain lowercase identifiers.

Each export becomes a `CREATE OR REPLACE FUNCTION` in the namespace's
schema, so give the namespace a schema of its own: `wasmer.new_instance`
does not check what is already there.

  * A function with the same name and argument types is replaced,
    whoever created it, without a warning. It keeps its owner and
    privileges. Loading a module into a namespace again replaces the
    functions of the exports it shares with the previous module this
    way.
  * Postgres refuses the replacement when that function returns another
    type (or has other `OUT` parameters), or names its parameters. Then
    `wasmer.new_instance` fails with `cannot change return type of
    existing function` or `cannot change name of input parameter`,
    after the module has been compiled, and creates none of the
    functions. That includes reloading a module whose export now
    returns another type. `DROP FUNCTION` the old function first, as
    the error's hint says. The module stays loaded in the connection.
  * Nothing is ever dropped. A function with the same name but other
    argument types stays next to the new one, as an overload, and so do
    the functions of exports that the new module no longer has. They
    keep calling the previous module, which stays registered. Remove
    the previous module with `wasmer.remove_module` (below), or load
    each new version of a module into a fresh schema.

## Inspect a WebAssembly instance

The extension provides three views, also in the `wasmer` schema:

  * `wasmer.modules` lists the registered modules, for every
    connection: `id` (the instance ID) and `size` (in bytes). A module
    has one row, however many namespaces it was loaded into. The modules
    themselves are in a table that only the extension reads and writes,
    as the role that created it: nobody else can read the bytes of a
    module, or change them behind its ID. A module whose bytes do not
    match its ID anyway is never loaded.
  * `wasmer.instances` has the `id` column, for the instances that
    this connection has loaded (the ID is a `uuid` derived from a hash
    of the module's bytes),
  * `wasmer.exported_functions` has the `instance_id`, `name`,
    `inputs` and `outputs` columns, for the instances that this
    connection has loaded, respectively for the instance ID
    of the exported function, its name, its input types and its output
    types. The types are `text[]` arrays of Postgres type names, one
    element per parameter or result, in order; an export without
    parameters or results has an empty array. A type that has no
    Postgres counterpart yet is `NULL`.

Let's see:

```sql
-- Select all WebAssembly instances.
SELECT * FROM wasmer.instances;

--                   id
-- --------------------------------------
--  d722d20e-4531-5706-a7e1-1a23f63cdfb7
-- (1 row)

-- Select all exported functions for a specific instance.
SELECT
    name,
    inputs,
    outputs
FROM
    wasmer.exported_functions
WHERE
    instance_id = 'd722d20e-4531-5706-a7e1-1a23f63cdfb7';

--  name |   inputs    | outputs
-- ------+-------------+---------
--  sum  | {int4,int4} | {int4}
-- (1 row)
```

## Remove a module

`wasmer.remove_module(id)` drops the functions that
`wasmer.new_instance` generated for the module with instance ID `id`,
in every schema, and unregisters it. It returns whether the module was
registered:

```sql
SELECT wasmer.remove_module('d722d20e-4531-5706-a7e1-1a23f63cdfb7');
```

  * Only the generated functions are dropped, recognised by the tag
    `wasmer.new_instance` gives them, a `SET wasmer.module = '<id>'`
    clause. Other functions in the schema stay, even one that calls the
    module, and so does one that a later module replaced. The schema
    stays too. A function that is tagged by hand (`ALTER FUNCTION …
    SET wasmer.module = '<id>'`) is dropped as well, and one whose tag
    is removed (`RESET wasmer.module`) stays.
  * The prefix `wasmer.` is reserved for the extension's settings: once
    the extension is loaded in the connection, a `wasmer.*` setting it
    does not declare is an error, a misspelt tag included, and
    `wasmer.module` accepts only an ID as `uuid::text` prints it.
    Before that, Postgres stores any value without checking it: a tag
    written by hand then is checked at the function's first call in a
    connection that has loaded the extension, which fails if the tag is
    not such an ID.
  * The functions are dropped with the caller's own rights: Postgres
    lets only their owner (or a member of it, or a superuser) drop
    them. When the caller may not drop one of them, nothing is removed.
    A module that two roles loaded into their own schemas is the same
    module, with one ID: neither can remove it while the other's
    functions are still there.
  * The connection that removed the module unloads its instance and
    frees its memory. Other connections that have loaded it keep their
    instance until they end, but the functions are gone and no new
    connection can load it again.

[download-simple-wasm]: https://github.com/wasmerio/wasmer-postgres/blob/master/examples/simple.wasm

## Limitations

  * An instance lives in the memory of the connection (the Postgres
    backend process) that loaded it, and every connection that calls
    a module's functions compiles and loads its own instance. Memory
    use grows with the number of such connections, about nine times
    the size of the module each.
  * Dropping a module's functions or schema leaves the module
    registered, in `wasmer.modules`: remove it with
    `wasmer.remove_module`.
  * WebAssembly code cannot be cancelled or timed out: a query cancel
    or a `statement_timeout` only takes effect once the exported
    function has returned. The same holds while a module is being
    loaded.
  * A module is compiled when it is loaded, on the calling
    connection's thread only.
  * Each instance reserves a large guarded region of virtual memory
    (several GiB, nothing of it resident until used). This is fine on
    64-bit Linux with the default overcommit settings.
  * WebAssembly modules that need imports (WASI for instance) cannot
    be instantiated.

# Benchmarks

Benchmarks are useless most of the time, but it shows that WebAssembly
can be a credible alternative to procedural languages such as
PL/pgSQL. Please, don't take those numbers for granted, it can change
at any time, but it shows promising results.

The benchmark computes the n-th Fibonacci number modulo 1 000 000 007
in a loop of n iterations, with 64-bit integers, in
[`benchmarks/fibonacci.rs`](benchmarks/fibonacci.rs) compiled to
[`benchmarks/fibonacci.wasm`](benchmarks/fibonacci.wasm) (the command is
at the top of the file), and in the PL/pgSQL function of
[`benchmarks/fibonacci.sql`](benchmarks/fibonacci.sql). Both return the
same result for every n.

[`benchmarks/run.sh`](benchmarks/run.sh) runs the benchmark against the
database that libpq's environment variables (`PGHOST`, `PGPORT`,
`PGDATABASE`, …) name. It first checks both functions against results
computed outside of them, and times nothing if one differs. Then it
prints the figures below:

  * **Per call** is the time of one call inside a query, from `EXPLAIN
    (ANALYZE, TIMING OFF) SELECT count(f(n)) FROM generate_series(1,
    calls)` divided by the number of calls.
  * **Per query** is the latency of `SELECT f(n)` as one client sees it
    over a TCP connection to localhost, from `pgbench -n -c 1 -T 10 -M
    prepared`.

Each figure is the median of 5 runs, measured with 0.2.0 (Wasmer 7.5,
Cranelift), on a release build of Postgres 18.6, on an Intel Core
i5-1035G1 under Linux:

<table>
  <thead>
    <tr>
      <th>Benchmark</th>
      <th>Runtime</th>
      <th align="right">Per call (µs)</th>
      <th align="right">Ratio</th>
      <th align="right">Per query (ms)</th>
      <th align="right">Ratio</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td rowspan="2">Fibonacci (n = 50)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">2.8</td>
      <td align="right">1×</td>
      <td align="right">0.028</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">8.8</td>
      <td align="right">3×</td>
      <td align="right">0.037</td>
      <td align="right">1.3×</td>
    </tr>
    <tr>
      <td rowspan="2">Fibonacci (n = 500)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">4.9</td>
      <td align="right">1×</td>
      <td align="right">0.034</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">85</td>
      <td align="right">17×</td>
      <td align="right">0.123</td>
      <td align="right">3.6×</td>
    </tr>
    <tr>
      <td rowspan="2">Fibonacci (n = 5000)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">25</td>
      <td align="right">1×</td>
      <td align="right">0.057</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">806</td>
      <td align="right">32×</td>
      <td align="right">0.977</td>
      <td align="right">17×</td>
    </tr>
  </tbody>
</table>

Most of a call's time for small n is the generated function itself,
not the WebAssembly code: its PL/pgSQL body and its `SET wasmer.module`
clause cost about 2.4 µs a call, and the call into WebAssembly that
they make about 0.5 µs. An iteration of the loop then costs about 5 ns
in WebAssembly and 160 ns in PL/pgSQL. Over a connection, the round
trip of about 25 µs costs as much as the WebAssembly function at
n = 5000, and more for smaller n.

# Test

The tests run in the private Postgres of `cargo-pgrx`, so run `cargo
pgrx init --pg18 download` once, then:

```shell
$ just test
```

# License

The entire project is under the MIT License. Please read [the `LICENSE` file][license].

[license]: LICENSE

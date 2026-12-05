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
`wasm`), and its functions and schema are renamed accordingly. See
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
EXTENSION wasmer`; there is no initialization function to call.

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

To instantiate a WebAssembly module, the `wasmer_new_instance` function
must be used. It has two arguments:

  1. The absolute path to the WebAssembly module, and
  2. A namespace used to prefix exported functions in SQL.

For instance, calling
`wasmer_new_instance('/path/to/simple.wasm', 'ns')` will create the
`ns_sum` function that is a direct call to the `sum` exported function
of the WebAssembly instance. Thus:

```sql
-- New instance of the `simple.wasm` WebAssembly module.
SELECT wasmer_new_instance('/absolute/path/to/simple.wasm', 'ns');

-- Call a WebAssembly exported function!
SELECT ns_sum(1, 2);

--  ns_sum
-- --------
--       3
-- (1 row)
```

Isn't it awesome? Calling Rust from Postgres through WebAssembly!

Let's inspect a little bit further the `ns_sum` function:

```sql
\x
\df+ ns_sum
Schema              | public
Name                | ns_sum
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

The Postgres `ns_sum` signature is `(integer, integer) -> integer`,
which maps the Rust `sum` signature `(i32, i32) -> i32`.

So far, only the WebAssembly types `i32` and `i64` are supported; they
respectively map to `integer` and `bigint` in Postgres. Exported
functions that take or return `f32` or `f64` are listed (as `numeric`)
but calling them raises an error, and `v128` is not supported.

The namespace is used as is to build the function name, which is then
quoted like any identifier: with the namespace `MyNs`, the function is
`"MyNs_sum"` and must be called with the double quotes. Lowercase
namespaces avoid that.

[download-simple-wasm]: https://github.com/wasmerio/wasmer-postgres/blob/master/examples/simple.wasm

## Inspect a WebAssembly instance

The extension provides two views, gathered together in the `wasmer`
schema:

  * `wasmer.instances` has the `id` and `wasm_file` columns,
    respectively for the instance ID, and the path of the WebAssembly
    module,
  * `wasmer.exported_functions` has the `instance_id`, `name`,
    `inputs` and `outputs` columns, respectively for the instance ID
    of the exported function, its name, its input types (already
    formatted for Postgres), and its output types (already formatted
    for Postgres).

Let's see:

```sql
-- Select all WebAssembly instances.
SELECT * FROM wasmer.instances;

--                   id                  |          wasm_file
-- --------------------------------------+-------------------------------
--  d722d20e-4531-5706-a7e1-1a23f63cdfb7 | /absolute/path/to/simple.wasm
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

--  name |  inputs   | outputs
-- ------+-----------+---------
--  sum  | int4,int4 | int4
-- (1 row)
```

## Limitations

  * An instance lives in the memory of the connection (the Postgres
    backend process) that created it. Another connection does not see
    it, and calling a generated function there raises ``Instance with
    ID `…` isn't found``, until `wasmer_new_instance` is called in
    that connection too.
  * WebAssembly code cannot be cancelled or timed out: a query cancel
    or a `statement_timeout` only takes effect once the exported
    function has returned. The same holds while a module is being
    loaded.
  * A module is compiled when it is loaded, on the calling
    connection's thread only.
  * Each instance reserves a large guarded region of virtual memory
    (several GiB, nothing of it resident until used). This is fine on
    64-bit Linux with the default overcommit settings.
  * An exported function that returns more than one value is listed in
    `wasmer.exported_functions`, but no SQL function is generated for
    it.
  * WebAssembly modules that need imports (WASI for instance) cannot
    be instantiated.

# Benchmarks

Benchmarks are useless most of the time, but it shows that WebAssembly
can be a credible alternative to procedural languages such as
PL/pgSQL. Please, don't take those numbers for granted, it can change
at any time, but it shows promising results. They were measured with
the 0.1.0 version (Wasmer 0.6, Postgres 10) and have not been measured
again since:

<table>
  <thead>
    <tr>
      <th>Benchmark</th>
      <th>Runtime</th>
      <th align="right">Time (ms)</th>
      <th align="right">Ratio</th>
    </tr>
  </thead>
  <tbody>
    <tr>
      <td rowspan="2">Fibonacci (n = 50)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">0.206</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">0.431</td>
      <td align="right">2×</td>
    </tr>
    <tr>
      <td rowspan="2">Fibonacci (n = 500)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">0.217</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">2.189</td>
      <td align="right">10×</td>
    </tr>
    <tr>
      <td rowspan="2">Fibonacci (n = 5000)</td>
      <td><code>wasmer-postgres</code></td>
      <td align="right">0.257</td>
      <td align="right">1×</td>
    </tr>
    <tr>
      <td>PL/pgSQL</td>
      <td align="right">18.643</td>
      <td align="right">73×</td>
    </tr>
  </tbody>
</table>

# Test

The tests run in the private Postgres of `cargo-pgrx`, so run `cargo
pgrx init --pg18 download` once, then:

```shell
$ just test
```

# License

The entire project is under the MIT License. Please read [the `LICENSE` file][license].

[license]: LICENSE

# Memory benchmark

Measures what each wasmer 7 object costs per loaded wasm file, and what stays behind after an entry
is dropped, to justify the extension's runtime layout of one `Engine` and one `Store` per instance.
It drives wasmer directly and does not need Postgres.

```sh
cargo build --release
./target/release/wasmer-postgres-memory-benchmark real.wasm 50
./target/release/wasmer-postgres-memory-benchmark ../../tests/wasm/tests.wasm 200
```

Linux only: it reads `/proc/self/statm` for VmSize and VmRSS and calls glibc's `malloc_trim`
before measuring what a drop released.

`real.wasm` (180 KB, 211 functions, 1 MiB initial memory, a data segment) is built from `real.c` with
`./build-wasm.sh`. It exports `touch(pages)`, which the last scenario calls to show the cost of
actually using linear memory.

## Results, 2026-12-05 (wasmer 7.5.0, 50 copies of `real.wasm`, mean of 2 runs)

| Per loaded file | heap | resident |
|---|---|---|
| `Engine::default()` | 468 B | 0 |
| `Store::new` | 352 B | 0 |
| `Module::new` (compile) | 1.63 MB | ~1.9 MiB |
| `Instance::new` | 49 KB | ~30 KiB |
| Module + Store + Instance, one shared Engine | 1.66 MB | ~1.8 MiB |
| Engine + Module + Store + Instance (extension layout) | 1.66 MB | ~1.8 MiB |
| extension layout + `touch(4)` (256 KiB of linear memory written) | 1.66 MB | ~2.0 MiB |

Retained after dropping all 50 entries, i.e. the reload case:

| Layout | heap | resident |
|---|---|---|
| one shared `Engine` | 32.1 MB | ~50 MiB |
| per-instance `Engine` | 0.2–0.35 MB | 0.4–1.5 MiB (noise) |

Heap figures count only blocks allocated during the scenario, on any thread: the allocator tags each
block with the scenario it came from, so wasmer freeing or resizing state that predates the baseline is
not charged and the figures cannot go negative. A pre-existing buffer that wasmer grows during the
scenario counts in full, so small "retained" values are an upper bound.
Resident figures come from the OS and cannot be scoped that way: each scenario trims malloc before its
baseline, but they still move by a few hundred KiB between runs.

The per-instance `Engine` + `Store` cost about 0.8 KB of heap on their own; between the two full layouts
the difference is a few KB, below the run-to-run noise of compiling. The compiled `Module` costs about
9× the wasm size in heap plus the executable pages in any layout, and only the
per-instance layout gives it back on drop. Every instance also reserves about 8 GiB of virtual
address space for its linear memory, resident only as touched.

# Compile vs deserialize

`compile-vs-deserialize` times what a backend does on the first call to a module it has not loaded
yet: compiling the wasm bytes, as the extension does, against deserializing the bytes of
`Module::serialize`, as a cache of compiled modules would. It compiles like the extension's
`runtime::compile` (Cranelift on one thread, rayon's global pool reduced to the calling thread),
with a new `Engine` per load. The deserialize time includes copying the bytes into an owned buffer,
as reading them from a table would. It then checks that a deserialized module gives the same
results as a compiled one, for every export that takes and returns `i32`s.

```sh
cargo build --release
./build-big-wasm.sh 2000    # generated/big-2000.wasm: real.c with 2000 generated functions
./target/release/compile-vs-deserialize real.wasm 10
./target/release/compile-vs-deserialize generated/big-2000.wasm 5
```

`build-big-wasm.sh <n>` builds `real.c` with `<n>` generated functions instead of 200
(`big-200.wasm` is `real.wasm`). The bulk is uniform, so the results show a trend, not what any
real module costs. The generated files are not committed.

## Results, 2026-12-11 (wasmer 7.5.0, Intel i5-1035G1, medians, range over three runs)

| module | wasm | serialized | compile | deserialize | instantiate |
|---|---|---|---|---|---|
| `tests/wasm/tests.wasm` | <1 KiB | 9 KiB | 0.7–0.8 ms | 0.02 ms | 0.01 ms |
| `real.wasm` | 175 KiB | 590 KiB | 127–149 ms | 0.13–0.25 ms | 0.05–0.10 ms |
| `big-2000` | 1.7 MiB | 5.6 MiB | 1.33–1.41 s | 1.6–1.9 ms | 0.4–0.5 ms |
| `big-8000` | 6.8 MiB | 22.4 MiB | 5.3–6.0 s | 6.1–7.2 ms | 1.6–1.9 ms |

Compiling costs about 0.8 ms per KiB of wasm, deserializing about 1 µs per KiB. The serialized
form is about 3.3× the size of the wasm. Every export compared gave the same result compiled and
deserialized.

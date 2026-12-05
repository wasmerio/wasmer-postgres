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

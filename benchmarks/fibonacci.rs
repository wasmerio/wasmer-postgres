//! The WebAssembly side of the benchmark: the n-th Fibonacci number modulo 1 000 000 007, as the
//! PL/pgSQL function of `fibonacci.sql` computes it. The modulus keeps every value in 64 bits, so
//! both compute the same result for any n. Build `fibonacci.wasm` with:
//!
//! ```shell
//! rustc --edition 2024 --target wasm32-unknown-unknown --crate-type cdylib \
//!     -C opt-level=3 -C strip=symbols benchmarks/fibonacci.rs -o benchmarks/fibonacci.wasm
//! ```

const MODULUS: i64 = 1_000_000_007;

/// 0 for n < 1, like the PL/pgSQL function.
#[unsafe(no_mangle)]
pub extern "C" fn fibonacci(n: i32) -> i64 {
    let (mut i, mut j) = (0, 1);
    for _ in 0..n {
        (i, j) = (j, (i + j) % MODULUS);
    }
    i
}

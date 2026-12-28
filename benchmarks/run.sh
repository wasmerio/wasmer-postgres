#!/bin/sh
# Runs the Fibonacci benchmark of the README: benchmarks/fibonacci.wasm against the PL/pgSQL
# function of benchmarks/fibonacci.sql. Both must return the expected results first, or nothing
# is timed.
#
# It connects with psql and pgbench as libpq's environment says (PGHOST, PGPORT, PGDATABASE, PGUSER,
# ...) and creates the extension if it is not there. It works in schemas fib_wasm and fib_plpgsql,
# which must not exist, and drops them at the end, and unregisters the module (wasmer.remove_module
# drops any other function of it too). PG_BIN names the directory of psql and pgbench if they are
# not first in PATH.
#
#     PGHOST=localhost PGPORT=5432 PGDATABASE=postgres benchmarks/run.sh
#
# RUNS (default 5) is the number of runs each figure is the median of, DURATION (default 10) the
# seconds of each pgbench run.
set -eu

dir=$(cd "$(dirname "$0")" && pwd)
bin=${PG_BIN:+$PG_BIN/}
runs=${RUNS:-5}
duration=${DURATION:-10}
sizes="50 500 5000"
tmp=$(mktemp -d)

psql() { command "${bin}psql" -X -q -v ON_ERROR_STOP=1 "$@"; }
# One value, unaligned and without a header.
value() { psql -A -t -c "$1"; }
median() { sort -g | awk '{ v[NR] = $1 } END { print v[int((NR + 1) / 2)] }'; }

created=
id=
cleanup() {
    if [ -n "$id" ]; then
        psql -c "SELECT wasmer.remove_module('$id')" >/dev/null || true
    fi
    if [ -n "$created" ]; then
        psql -c 'DROP SCHEMA fib_wasm, fib_plpgsql CASCADE' >/dev/null 2>&1 || true
    fi
    rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 1' HUP INT TERM

# The module is sent by the client, as hex, so that the server need not see the file.
module=$(od -A n -v -t x1 "$dir/fibonacci.wasm" | tr -d ' \n')
psql -c 'SET client_min_messages = warning' -c 'CREATE EXTENSION IF NOT EXISTS wasmer'
# One -c runs as one transaction: both schemas or neither, and only then are they ours to drop.
psql -c 'CREATE SCHEMA fib_wasm; CREATE SCHEMA fib_plpgsql'
created=1
id=$(value "SELECT wasmer.new_instance('\\x$module'::bytea, 'fib_wasm')")
psql -c 'SET search_path = fib_plpgsql' -f "$dir/fibonacci.sql"

# fib(n) mod 1 000 000 007, computed with exact integers, outside of both implementations.
wrong=$(value "SELECT count(*) FROM (VALUES (-5, 0), (0, 0), (1, 1), (2, 1), (50, 586268941),
                   (93, 720754435), (500, 550656477), (5000, 976496506)) AS expected (n, fib)
               WHERE fib_wasm.fibonacci(n) IS DISTINCT FROM fib
                  OR fib_plpgsql.fibonacci(n) IS DISTINCT FROM fib")
if [ "$wrong" -ne 0 ]; then
    echo "run.sh: $wrong expected result(s) differ, nothing timed" >&2
    exit 1
fi

# Microseconds per call of `$1`, from a query that makes `$2` of them.
per_call() {
    for _ in $(seq "$runs"); do
        value "EXPLAIN (ANALYZE, TIMING OFF, FORMAT JSON)
               SELECT count($1) FROM generate_series(1, $2)" \
            | grep -o '"Execution Time": [0-9.]*' | awk -v calls="$2" '{ print $3 * 1000 / calls }'
    done | median
}

# Milliseconds per query `SELECT $1`, as pgbench sees it.
per_query() {
    printf 'SELECT %s;\n' "$1" >"$tmp/query.sql"
    for _ in $(seq "$runs"); do
        "${bin}pgbench" -n -c 1 -T "$duration" -M prepared -f "$tmp/query.sql" 2>/dev/null \
            | awk '/latency average/ { print $4 }'
    done | median
}

echo "Each figure is the median of $runs runs."
printf '%-6s %-10s %16s %16s\n' n runtime 'per call (us)' 'per query (ms)'
for n in $sizes; do
    for runtime in wasm plpgsql; do
        # About as many iterations in each query: PL/pgSQL is the slower one by far.
        if [ "$runtime" = wasm ]; then calls=200000; else calls=$((2000000 / n)); fi
        call="fib_$runtime.fibonacci($n)"
        printf '%-6s %-10s %16s %16s\n' "$n" "$runtime" \
            "$(per_call "$call" "$calls")" "$(per_query "$call")"
    done
done

echo
echo "Where the time of a call goes, in microseconds per call:"
printf '  %-40s %s\n' \
    'generated function, n = 1' "$(per_call 'fib_wasm.fibonacci(1)' 200000)" \
    'its internal function, called directly' \
    "$(per_call "wasmer._invoke_function_oneret('$id', 'fibonacci', ARRAY[1]::int8[])" 200000)" \
    'the query alone' "$(per_call 1 200000)"

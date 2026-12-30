# Generate PostgreSQL functions from Terlan exports

Build a trusted portable library, then run `terlan-pg` to generate a
PostgreSQL module and its registration SQL. All implementation stays in
ordinary Terlan modules. A query supplies typed data to a fixed function.

## Build the bindings

Run from the terlan-postgres repository root on Linux x86-64. Use GNU
Make, C11 and C++17 compilers, GNU binutils, PostgreSQL and matching
server development headers. Set `TERLAN_ROOT` to the Terlan checkout
with the self-hosted compiler, standard library and public embedding ABI.
The default assumes sibling checkouts. Build the compiler in that checkout
first if `bin/terlc` is missing or predates `--export`.

```sh
export TERLAN_ROOT="$(realpath ../terlan)"
make -C functions
"$TERLAN_ROOT/bin/terlc" --build --std "$TERLAN_ROOT/std" \
    --export inventory.Stock.reorder --export inventory.Stock.label \
    functions/_build/Stock.tlib functions/examples/Stock.terl
functions/terlan-pg functions/_build/Stock.tlib inventory "$PWD/functions/_build/stock-v1"
```

The arguments are the TLIB file, a target database schema name and a
**new** output directory. Set `PG_INCLUDEDIR_SERVER` to override the headers
reported by `pg_config`. The [generator](generator/generate.cpp) reads
the export table through the public C ABI. It derives the SQL name from
the last component of each export and quotes identifiers, preserving case.
Overloads must have distinct input signatures. Identifiers are limited to
63 ASCII letters, digits or underscores and cannot start with a digit.

| Terlan | PostgreSQL |
| --- | --- |
| Int | bigint |
| Float | double precision |
| Bool | boolean |
| String | text |
| Bytes | bytea |

Use a UTF-8 database, finite float inputs and strings without embedded NUL
bytes. Functions are strict, volatile and parallel unsafe. NULL arguments
produce NULL without invoking Terlan. The server's argument count limit
also applies.

The resulting directory contains two files.

- `functions.so` embeds the inspected library and generated C entry points.
  The shared [bridge](bridge/bridge.c) checks PostgreSQL signatures
  against the loaded exports before converting values.
- `install.sql` registers those entry points using `CREATE FUNCTION` with
  `LANGUAGE C`. The script references the absolute module path. It leaves
  existing functions in place and fails on a conflicting signature.

The module is built for a particular PostgreSQL server installation and
uses the build tree's evaluator, standard library directory and shared
library. Keep those paths accessible to the server and writable only by
trusted maintainers. Use a fresh path for each build. Load trusted native
modules only, with an authorized database administrator in a controlled
environment. Review the generated declarations and grants before deploying.
For a fresh disposable database, an administrator could run

```sh
psql -X -v ON_ERROR_STOP=1 -1 -c 'CREATE SCHEMA inventory' -f "$PWD/functions/_build/stock-v1/install.sql"
```

## Generate bindings from a Terlan build script

Pass the path to `functions/terlan-pg` as the first argument to
[postgres.Functions.build](../src/postgres/Functions.terl). The function
returns `Result[Unit, Error]` and runs the generator with separate arguments.
It needs process permission and the same environment as the command above.
It creates the files without opening a database connection. See the
[executable example](tests/Generate.terls).

## Call from a typed template

The [inventory report](examples/Report.terl) takes a transaction connection. PostgreSQL
calls two functions from [Stock.terl](examples/Stock.terl) for each selected product.

```terlan
connection.sql[Line] {
    SELECT code, inventory.reorder(quantity, ${minimum}) AS units,
           inventory.label(code, quantity, ${minimum}) AS label
    FROM products
    WHERE project = ${project}
    ORDER BY code
}
```

PostgreSQL owns the query and its transaction. The worker receives only
the column values and parameters, with no connection handle. Each SQL
expression caches a worker across rows. The bridge checks cancellation
between calls. Measure the per-row cost before running large scans.

## Run the integration check

Run as an unprivileged user. The database check uses a prepared SQL query.

```sh
make -C functions check
```

Set `PG_BINDIR` to override the server and client tools reported by
`pg_config`. The test uses a new cluster on a private Unix socket with
TCP disabled and removes the cluster on exit. The [check](tests/check.sh)
covers all five scalar kinds, duplicate signatures, NULL handling and error
propagation. Turlo's `make test-sql-exports-db` exercises the application
connection and savepoints.

To run the same checks with SQL generated from [Report.terl](examples/Report.terl),
use `make -C functions check-template`. This requires a compiler supporting
`--sql-verifier` and `jq`. Set `TEMPLATE_ROOT` to that compiler checkout if
it differs from `TERLAN_ROOT`. The target builds the native verifier with
Cargo unless `SQL_VERIFIER` points to an existing executable. It checks
the bound parameter types and executes the generated statement with psql.

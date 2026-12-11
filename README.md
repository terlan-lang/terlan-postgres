# terlan-postgres

Import `postgres.Driver` and call `Driver.connect(url)` to obtain an actor-owned PostgreSQL pool. The pool uses the existing `std.db.Postgres` query and transaction operations. Live execution currently requires a Terlan runtime with the `postgres-libpq` feature.

## Offline SQL verification

Set `sql_verifier = "terlan-postgres"` under `[build]` in the application's `terlan.toml`. Use the alias of the pinned Git dependency if you gave it a different name. After `terlc package fetch`, `terlc check` loads the package's `sql-verifier-v1.wasm` from that revision. It runs offline with no host imports. Errors point to the SQL template in Terlan source.

For standalone use, build the same verifier with `cargo build --locked --manifest-path verifier/Cargo.toml`. It reads one bound SQL statement from standard input. Pass the number of Terlan interpolations as its argument. A successful check exits with status 0. A syntax error, an unexpected parameter, or a missing parameter produces a diagnostic on standard error.

```sh
verifier/target/debug/terlan-postgres-verify 1 <<'SQL'
SELECT id FROM users WHERE id = $1 LIMIT 1
SQL
```

The verifier uses the PostgreSQL dialect of `sqlparser` and runs offline without libpq. It checks statement syntax and parameter positions. The compiler currently provides result-shape inference and schema checks.

To refresh the shipped Wasm module after editing the verifier, build from the repository root with Rust 1.96 and the `wasm32-unknown-unknown` target.

```sh
cargo build --locked --release --lib --manifest-path verifier/Cargo.toml --target wasm32-unknown-unknown
cp verifier/target/wasm32-unknown-unknown/release/terlan_postgres_verify.wasm sql-verifier-v1.wasm
```

The same module exports `sql_analyze` for compilers that send typed slots. Its input contains bound SQL, the ordered Terlan scalar types, and an optional verified catalog snapshot. The response supplies the operation, transaction requirement, cardinality, and projected fields. For simple single-table selects, the snapshot also supplies column types and nullability. Run the same analysis from the package root with the standalone executable.

```sh
verifier/target/debug/terlan-postgres-verify --analyze <<'JSON'
{"sql":"SELECT id FROM users WHERE active = $1 LIMIT 1","parameters":["Bool"]}
JSON
```

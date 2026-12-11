# terlan-postgres

Import `postgres.Driver` and call `Driver.connect(url)` to obtain an actor-owned PostgreSQL pool. The pool uses the existing `std.db.Postgres` query and transaction operations. Live execution currently requires a Terlan runtime with the `postgres-libpq` feature.

## Offline SQL verification

Build the package verifier with `cargo build --locked --manifest-path verifier/Cargo.toml`. It reads one bound SQL statement from standard input. Pass the number of Terlan interpolations as its argument. A successful check exits with status 0. A syntax error, an unexpected parameter, or a missing parameter produces a diagnostic on standard error.

```sh
verifier/target/debug/terlan-postgres-verify 1 <<'SQL'
SELECT id FROM users WHERE id = $1 LIMIT 1
SQL
```

The verifier uses the PostgreSQL dialect of `sqlparser` and runs offline without libpq. It checks statement syntax and parameter positions. Schema validation and automatic dispatch from `terlc check` to the package verifier are pending. The compiler still uses its built-in checks.

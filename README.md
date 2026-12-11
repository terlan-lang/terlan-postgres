# terlan-postgres

Import `postgres.Driver` and call `Driver.connect(url)` to obtain an actor-owned PostgreSQL pool. The pool uses the existing `std.db.Postgres` query and transaction operations. Live execution currently requires a Terlan runtime with the `postgres-libpq` feature.

## Migrations

`postgres.Commands.run()` implements the application command protocol for
apply, status, snapshots, and guarded development rebuilds. Turlo-generated
applications import this runner. Non-web projects can pin and fetch this package,
then run `terlan-migrations init --adapter postgres.Commands` from their project
root. The initializer creates `scripts/Migrate.terls` without replacing an
existing script or changing the project's dependencies. Create `db/migrations`
with `terlan-migrations new NAME`, set the database URL, and use `terlc db` or run
the script directly. Application-specific scripts can still call `Migrations`
functions themselves.

Live `terlc db` commands require the application runner. A missing script fails
with `db.migration.adapter_missing` before dependency startup or a database
connection. Offline migration creation, validation, and status remain available
without a runner.

`terlc run tests/InitAdapter.terls`, with `TERLC` and `TERLAN_MIGRATIONS` set,
checks the initializer with an independent non-web command module, including
invalid arguments and preservation of an existing application script.

`tests/InitializedCommands.terls` exercises an initialized non-web library
against a disposable PostgreSQL database. Set `TERLC`, `TERLAN_MIGRATIONS`,
`TERLAN_DATABASE_URL`, and `TERLAN_POSTGRES_REV` to the immutable package revision
under test. That revision must be fetchable or present in `TERLAN_PACKAGE_CACHE_DIR`.
The script verifies apply, replay, status, snapshots, and guarded rebuilds using
the generated entry point and compiler compatibility commands.

`postgres.Migrations.apply(pool, directory, planner)` returns the number of newly applied migrations. `Migrations.status(pool, directory, planner)` returns the shared tool's status report. `planner` is the path to the `terlan-migrations` executable. These operations require the runtime's `Postgres.batch_execute` operation.

The package acquires the transaction advisory lock shared with `terlc db`, creates the existing `terlan_schema_migrations` history table when needed, and reads history under the lock. It passes that history to the database-independent planner over standard input. Pending SQL batches and their parameterized history inserts execute in one transaction. Any failure rolls back all pending migrations in that call. A competing migration receives a lock-conflict error. Already applied migrations retain their original checksums.

Migration SQL is trusted application code. The complete batch goes to PostgreSQL, preserving dollar-quoted function bodies and semicolons within strings. Migration files must leave transaction control to the adapter.

Batches can contain query statements; their result rows are discarded. On an
error, the driver drains the result stream before rollback or connection reuse
and preserves the original database error. The migration regression covers
query results at both ends of a batch and recovery after a failed statement.

`Migrations.rebuild_development(url, directory, planner, development, confirmed)` drops and recreates the public schema, then reapplies every local migration. Both flags must be true. The adapter validates the URL before connecting and admits only explicit loopback hosts. It rejects protected transport, connection-routing query overrides, and ambient libpq service, host-address, or TLS overrides. The reset and migration writes share one locked transaction, so a failed rebuild restores the old schema and data. This operation is intended for disposable development databases.

`terlc run tests/DevelopmentDatabase.terls` checks these guards without connecting. To check environment overrides, run the script with `-- --environment-override` and either `PGHOSTADDR` or `PGSERVICE` set.

Non-web applications can call the migration API directly. They can also provide `scripts/Migrate.terls` in their own Terlan project for the compiler's database command to invoke. The script receives action, absolute migration directory, development flag, and confirmation flag as arguments. `TERLAN_DATABASE_URL` carries the connection URL and `TERLAN_MIGRATIONS` identifies the planner. The action is `apply`, `status`, `rebuild`, or `reset`. The script selects its pinned provider through ordinary imports. Set `TERLC` to the compiler executable and run `terlc run tests/LegacyCli.terls` to check this delegation contract without connecting to a database.

Run `terlc run tests/Migrations.terls` from this repository with `TERLAN_DATABASE_URL` pointing to an empty disposable database and `TERLAN_MIGRATIONS` pointing to the planner. The test creates a probe table and migration history, exercises rollback, replay, and guarded rebuilds, and leaves its database data for inspection.

`Migrations.snapshot(pool, directory, planner, output, check)` captures or checks
the schema while holding the shared migration lock. `postgres.Snapshots.catalog`
owns the PostgreSQL catalog query, executed as one statement. The adapter sends
the catalog and locked migration history to `terlan-migrations snapshot` over
stdin. The tool rejects pending or mismatched migrations, computes the existing
version-one fingerprints, and writes or checks the requested file. A failed
check leaves the file unchanged.

For the compiler's `snapshot` action, `scripts/Migrate.terls` receives the
absolute migration directory, absolute output path, and check flag after the
action. This replaces the development/confirmation arguments for that action.
The compiler resolves relative output paths before entering the project root.

Run `terlc run tests/SnapshotTool.terls` with `TERLAN_MIGRATIONS` set for offline
protocol tests. Run `terlc run tests/Snapshots.terls` with `TERLAN_MIGRATIONS`
and a disposable `TERLAN_DATABASE_URL` for catalog coverage, comparison with
the saved legacy snapshot fixture, lock contention, and drift checks.

## Offline SQL verification

Set `sql_verifier = "terlan-postgres"` under `[build]` in the application's `terlan.toml`. Use the alias of the pinned Git dependency if you gave it a different name. After `terlc package fetch`, `terlc check` loads the package's `sql-verifier-v1.wasm` from that revision. It runs offline with no host imports. Errors point to the SQL template in Terlan source.

For standalone use, build the same verifier with `cargo build --locked --manifest-path verifier/Cargo.toml`. It reads one bound SQL statement from standard input. Pass the number of Terlan interpolations as its argument. A successful check exits with status 0. A syntax error, an unexpected parameter, or a missing parameter produces a diagnostic on standard error.

```sh
verifier/target/debug/terlan-postgres-verify 1 <<'SQL'
SELECT id FROM users WHERE id = $1 LIMIT 1
SQL
```

Both entry points use the PostgreSQL dialect of `sqlparser` and run offline without libpq. The count-only entry point checks statement syntax and parameter positions.

To refresh the shipped Wasm module after editing the verifier, build from the repository root with Rust 1.96 and the `wasm32-unknown-unknown` target.

```sh
cargo build --locked --release --lib --manifest-path verifier/Cargo.toml --target wasm32-unknown-unknown
cp verifier/target/wasm32-unknown-unknown/release/terlan_postgres_verify.wasm sql-verifier-v1.wasm
```

Terlan 0.0.11 requires the module's `sql_analyze` export for typed SQL. Its input contains bound SQL, the ordered Terlan scalar types, and an optional verified catalog snapshot. The response supplies the operation, transaction requirement, cardinality, and projected fields. For simple single-table selects, the snapshot also supplies column types and nullability. Run the same analysis from the package root with the standalone executable.

```sh
verifier/target/debug/terlan-postgres-verify --analyze <<'JSON'
{"sql":"SELECT id FROM users WHERE active = $1 LIMIT 1","parameters":["Bool"]}
JSON
```

# terlan-postgres

Import `postgres.Driver` and call `Driver.connect(url)` to obtain an actor-owned PostgreSQL pool. The pool uses the existing `std.db.Postgres` query and transaction operations. Live execution currently requires a Terlan runtime with the `postgres-libpq` feature.

This initial package provides the runtime entry point used by Turlo application templates. The main compiler currently provides PostgreSQL SQL-template verification. Moving the verifier into this package is a separate implementation step.

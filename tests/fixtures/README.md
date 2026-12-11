# Snapshot compatibility fixture

`schema-v1.json` was captured from PostgreSQL 18 using the legacy Terlan 0.0.11
compiler snapshot command before its built-in catalog adapter was removed.
Its migration input is the fixed SQL and filename in `tests/Snapshots.terls`.

The package test compares the complete serialized output, including migration
identity, schema fingerprint, enum declaration order, generated and identity
columns, constraints, indexes, and views. Keep this fixture independent of the
package capture implementation; changes require reviewing snapshot compatibility.

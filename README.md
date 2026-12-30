# terlan-postgres

Import `postgres.Driver` and call `Driver.connect(url)` to obtain an actor-owned PostgreSQL pool. The pool uses the existing `std.db.Postgres` query and transaction operations. Live execution currently requires a Terlan runtime with the `postgres-libpq` feature.

## Server-side functions

To call compiled Terlan functions from PostgreSQL, use the optional
[functions component](functions/README.md). Run `make -C functions` to build
the generator. The `functions/terlan-pg` command reads a compiled library's
export table and produces a server module and SQL declarations.
[postgres.Functions.build](src/postgres/Functions.terl) exposes the same
command to trusted Terlan build scripts.

Applications using only the driver, migrations or SQL verifier can skip
this build. They do not need PostgreSQL server development headers.

## Row triggers and notifications

Use [Terlan row triggers](functions/README.md#row-triggers) to validate,
skip or modify writes and publish a payload from an `AFTER` trigger.
[postgres.Notifications](notifications/README.md) delivers committed
notifications to a Terlan callback on a dedicated connection. It also
works with ordinary SQL `NOTIFY` and `pg_notify` calls. The listener only
needs the optional libpq helper and the self-hosted Terlan toolchain.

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

The adapter follows domain chains to their base type and carries inherited
`NOT NULL` constraints into column nullability. It records domain names,
base types and user-defined cast signatures in `providerMetadata` when
present. The catalog uses qualified names and stable ordering. Changing
this evidence changes the snapshot fingerprint. Refresh the snapshot
after adding or removing a domain or cast.

For direct column casts in a projection or `RETURNING`, the verifier
uses the captured source and target names. For example, given a domain
`public.sku` over required text and a function cast from `phase` to
`bigint`, the following columns decode as `String` and `Option[Int]`.

```sql
SELECT code::public.sku AS code, state::bigint AS available FROM stock
```

Binary casts preserve input nullability. A cast function may return NULL
even for a non-null input, so its result is optional unless the target
domain forbids nulls. The snapshot describes output types. PostgreSQL
executes the conversion and checks domain constraints. Custom casts in
arbitrary expressions and implicit conversions involving custom types
still need live verification.

For an enum column, `visibility::text` preserves nullability when the
snapshot lists the enum under its exact schema and name. PostgreSQL uses
the enum's output function for this conversion, so no cast entry is needed.

Formatting a timestamp with `to_char` can return SQL NULL for an infinite
value. Use the original timestamp as a text fallback to keep infinity
distinct from a missing value.

```sql
SELECT coalesce(
    to_char(timezone('UTC', created_at), 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
    created_at::text
) AS created_at
FROM events
```

For a `timestamptz` column this returns UTC text for finite instants,
`infinity` or `-infinity` for the two special values, and NULL for a missing
instant. The verifier derives the result's nullability from the column.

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

Terlan 0.0.11 requires the module's `sql_analyze` export for typed SQL. Its input contains bound SQL, the ordered Terlan scalar types, and an optional verified catalog snapshot. The response supplies the operation, transaction requirement, cardinality, and projected fields.

For physical tables, the verifier checks column references in the select list, filters, grouping, aggregate conditions and ordering against the snapshot. A standalone output alias can appear in `GROUP BY` and `ORDER BY`. Nested queries have independent bindings. The outer table's snapshot cannot validate those bindings.

The verifier resolves a chain of inner, left, right and full joins with
`ON`, plus cross joins. Each condition sees only the tables introduced so
far. Qualify shared names and give repeated tables distinct aliases. An
outer join makes every column on a potentially missing side nullable, even
when the stored column is required.

```sql
SELECT p.code, w.display_name AS backup
FROM products p
LEFT JOIN warehouses w ON w.project = p.project AND w.code = p.backup
WHERE p.project = $1
```

With required text columns, `code` decodes as `String` and `backup` as
`Option[String]`. An inner join makes both fields required.

For `USING`, a bare `*` starts with the shared keys in the order written,
then the remaining left and right columns. `NATURAL` takes the common
names in left input order. Qualified references such as `p.code` and
`p.*` keep the columns of the original input, including any nullability
introduced by an outer join. With two required keys, `FULL JOIN ... USING
(code)` yields a required `code` and two optional qualified keys.
Merged keys and set operations use the same common type rules. Within
each of the following groups, the verifier selects the later type.

- `smallint`, `integer`, `bigint`, `numeric`, `real`, `double precision`
- `date`, `timestamp`, `timestamp with time zone`
- `time`, `time with time zone`

For `text`, `varchar` and `character`, PostgreSQL permits conversions in
both directions and keeps the first input type. A resolved database type
can still lack a Terlan SQL row decoder. For example, combining a bigint
and a decimal yields `numeric`. To return the exact decimal as a string,
cast the combined column to `text` in an outer query.

Nonrecursive `WITH` queries and subqueries in `FROM` expose
their projected names, order, types and nullability to the enclosing query.
For example, `WITH totals(depot, lines) AS (SELECT warehouse, count(*) AS n
FROM products GROUP BY warehouse) SELECT lines FROM totals` yields a required
integer. Selecting the same field on the right of a left join yields an
optional integer. A CTE can also expose a supported write's `RETURNING`
fields. Names follow query scope, so a local `products` can shadow the
table while `public.products` still names the physical table.

For `UNION`, `INTERSECT` and `EXCEPT`, including their `ALL` forms, the
verifier matches columns by position. The first input supplies the names
visible to the caller and to the final `ORDER BY`. Both inputs must have
the same number of columns. Domains and other conversions outside the
supported groups may require a live catalog.

| Operator | When a result field can be null |
|---|---|
| `UNION` | Either input permits null |
| `INTERSECT` | Both inputs permit null |
| `EXCEPT` | The left input permits null |

In an inner, cross or left join, a `LATERAL` subquery can read preceding
inputs. Local aliases take precedence over outer aliases. An unqualified
`*` expands only local columns. For example, the following query keeps a
warehouse even when it has no products.

```sql
SELECT w.code AS depot, best.code AS product
FROM warehouses w
LEFT JOIN LATERAL (
    SELECT p.code FROM products p
    WHERE p.project = w.project AND p.warehouse = w.code
    ORDER BY p.quantity DESC, p.code LIMIT 1
) best ON true
```

The limit applies once per warehouse. The outer `product` is optional
even when the stored code is required. A right or full join cannot
expose its left input to a correlated right subquery.

An explicit join binds more tightly than a comma. In
`FROM warehouses w, catalog_aliases c LEFT JOIN products p ON ...`,
the join condition can reference `c` and `p`. Put conditions involving
`w` in the outer `WHERE` or change the join structure. The left join
makes only the product columns optional. A bare `*` lists the warehouse
columns first, followed by the joined columns. `USING` and `NATURAL`
merge keys within their join group. A later `LATERAL` subquery may
also read the preceding comma groups.

`WITH RECURSIVE` resolves dependencies between named queries, including
forward references. For a self-reference, the first arm of `UNION` or
`UNION ALL` defines the working columns. The second arm must produce the
same number of columns and preserve the starting types after PostgreSQL
chooses the common type. For example, an `integer` seed cannot widen to
`bigint` during recursion.

```sql
WITH RECURSIVE seq(n) AS (
    SELECT 1
    UNION ALL
    SELECT n + 1 FROM seq WHERE n < 10
)
SELECT n FROM seq ORDER BY n
```

The verifier propagates possible nulls until the column types stabilize.
It checks the query structure without executing the recursion. Use a
stopping condition with `UNION ALL`. With `UNION`, duplicate elimination
applies to the entire row, so adding a changing depth can prevent a cycle
from terminating.

An ordinary nested `WITH` introduces each name after its definition.
In the example below, the inner `depots` reads the outer `depots` and
then hides it within `selected`. The enclosing `WITH RECURSIVE` makes
the later definition visible to the earlier one.

```sql
WITH RECURSIVE selected AS (
    WITH depots AS (SELECT code FROM depots WHERE code = 'east')
    SELECT code FROM depots
), depots AS (
    SELECT code FROM warehouses WHERE project = 'network'
)
SELECT code FROM selected
```

PostgreSQL rejects mutual recursion between separate CTEs. Expressions
without a known result type still need database verification.

After `WITH`, the outer statement determines the operation and result. An outer `INSERT`, `UPDATE` or `DELETE` returns an affected-row count without `RETURNING` and a list of records with it. The snapshot still checks a single physical write target. A `LIMIT 1` inside a CTE applies only to that CTE. An outer `SELECT` keeps its own projection and cardinality even when a CTE deletes rows.

The verifier requires an active transaction for `FOR UPDATE` and `FOR SHARE` anywhere in a query or write, including CTEs, subqueries and insert sources. The current parser rejects `FOR NO KEY UPDATE` and `FOR KEY SHARE`.

For single-table writes, the verifier checks the insert column list, update targets and assignment expressions, update and delete predicates, and column references in `RETURNING`. Direct fields, aliases and wildcards use the same snapshot types, nullability and column order as reads. For example, `UPDATE products AS p SET quantity = p.quantity + 1 RETURNING p.quantity AS units` gives `units` the stored type of `quantity`.

The package checks directly bound values in `INSERT … VALUES`, single-column `UPDATE` assignments and `ON CONFLICT … DO UPDATE`. Integer and OID columns expect `Int`, Boolean columns expect `Bool`, and text columns expect `String` (reported as `Binary` in the verifier ABI). For example, `SET quantity = $1` on a bigint column rejects a string. Use `SET quantity = $1::bigint` when PostgreSQL should convert text. PostgreSQL checks the cast at runtime.

Each values row follows the stated column order. Without a column list the first row sets the width using the table's catalog order. Later rows must have the same width. The verifier leaves assignment conversions, insert-select sources and custom types to PostgreSQL.

Single-table filters use the same binding rules for direct comparisons in either order, including `IS DISTINCT FROM`, `IS NOT DISTINCT FROM`, `BETWEEN` and `IN` lists. For example, `WHERE $1 <= p.revision AND p.project = $2` expects an integer revision and a text project. The checks apply to reads, updates, deletes and conflict guards. Parentheses preserve the check. Explicit casts and columns in nested queries retain their own type and scope rules.

The verifier resolves binary `+`, `-`, `*`, `/` and `%` on built-in integer operands in aliased projections, supported aggregates and `RETURNING`. A parameter beside a known integer requires a Terlan `Int`. For example, `(quantity - $1) * $2 AS units` preserves the bigint type of a bigint quantity. A comparison such as `quantity - $1 >= $2` also checks the threshold. Mixed integer widths widen to the larger type. A nullable operand makes the result nullable. PostgreSQL handles overflow and division by zero at runtime. Expressions such as `$1 + $2` without a known operand need live verification.

For integer expressions, `abs` preserves the input width. The verifier
recognizes `gcd` and `lcm` when an integer or bigint argument selects a
known overload. It checks a bound second operand in either position and
propagates SQL NULL from either argument. Two smallints or a smallint
with an untyped parameter leave the overload ambiguous. Use a mapped
integer or bigint operand to disambiguate. Custom schemas and signatures
require PostgreSQL resolution.

For a single text input, the verifier describes `lower`, `upper`, `btrim`,
`ltrim`, `rtrim`, `reverse` and standard `TRIM` as text. `length`, `char_length`,
`character_length` and `ascii` produce an integer. These operations preserve SQL NULL.
For example, `CHAR_LENGTH(LOWER(product_description)) AS letters` needs
`Option[Int]` when the description is nullable. Supplying a required fallback
with `COALESCE` makes the result an `Int`. A parameter used directly as
the text input must be a Terlan `String`.

`left`, `right` and `repeat` accept text and an integer (int4) and return text.
The two forms of `substr` take a text value, an int4 start and an optional
int4 length. `replace` takes three text values. Both return text and propagate
NULL from any argument. For a schema-qualified call, spell it
`pg_catalog."substr"(...)` because the SQL parser reserves the bare name
for the unqualified form.
For two text arguments, `textcat` returns text, `strpos` returns an integer
and `starts_with` returns a Boolean. Either nullable argument makes these
results optional. Custom schemas, other overloads
and unsupported signatures still need live database verification.

Ordinary calls to `concat` return text even when every input is NULL.
`concat_ws` skips NULL values after its text separator. A nullable separator
makes the result `Option[String]`. Both `num_nulls` and `num_nonnulls` return
an `Int` for mixed inputs. The verifier checks column references and nested
function arguments throughout the list. Give direct parameters in polymorphic
positions an explicit SQL type such as `$1::text` so PostgreSQL can resolve
them. A bound separator already has a text context.

For catalog `json` and `jsonb` columns, `->` returns the input document
type and `->>` returns text. Both are nullable even on a required column
because a path can be missing. A bare selector such as `settings -> $1`
binds a text key. Use `settings -> $1::integer` for an array index. The
JSONB key test `settings ? $1` returns false for a missing key and SQL NULL
for an absent document. The verifier follows these types through nested
extractions, `json_typeof`, `jsonb_typeof`, `json_array_length` and
`jsonb_array_length`. PostgreSQL checks the document contents at execution.
For example, an array length call on a JSON object fails.

Boolean projections preserve SQL's unknown result. For a nullable text column,
`description LIKE $1 AS matched` needs `Option[Bool]`. Use
`(description LIKE $1) IS TRUE AS matched` for a required `Bool` that treats
missing descriptions as false. Comparisons, ranges, lists, patterns and
logical combinations can yield null. Truth tests, null checks, `EXISTS` and
`IS DISTINCT FROM` always return a Boolean. A direct pattern parameter
requires a string. Bare parameters in `WHERE`, `HAVING`, `AND`, `OR` and
`NOT` require Boolean values.

For `ON CONFLICT`, the verifier checks named key columns for both actions. It checks assignment targets, expressions and the optional update predicate against the target table. The `EXCLUDED` binding is available in the update expressions and predicate. Use the target alias to refer to the stored row.

```sql
INSERT INTO products AS stored (project, code, warehouse, quantity)
VALUES ($1, $2, $3, $4)
ON CONFLICT (project, code) DO UPDATE SET
    quantity = stored.quantity + EXCLUDED.quantity,
    revision = stored.revision + 1
WHERE stored.revision = $5
RETURNING stored.quantity AS units, stored.revision
```

When the snapshot includes index definitions, the verifier checks plain conflict keys against unique indexes. For a primary key on `(project, code)`, either column order works. Asking for `(project)` alone requires its own unique index. Columns listed in `INCLUDE` do not participate in the key.

With constraint metadata, `ON CONFLICT ON CONSTRAINT products_pkey` checks the name and constraint kind on the target table. Deferrable constraints cannot arbitrate conflicts. Exclusion constraints support `DO NOTHING` only. A target is optional for `DO NOTHING` and required for `DO UPDATE`. See [PostgreSQL INSERT](https://www.postgresql.org/docs/18/sql-insert.html#SQL-ON-CONFLICT).

Missing catalog sections, unrecognized index definitions, expression indexes and predicate implication can require a live check. PostgreSQL still checks insert sources. Multi-table writes such as `UPDATE … FROM` and `DELETE … USING`, computed results with unknown types and `OLD` or `NEW` transition rows can lack a snapshot result descriptor. Check those queries against the database.

Alias computed results explicitly. The verifier describes `count(*)`, `count(column)` and `count(DISTINCT column)` as non-null bigint, including counts over nullable inputs. For direct smallint, integer, bigint and text columns, `min` and `max` retain the input type. Sums of smallint or integer inputs return bigint. For bigint input, use `sum(quantity)::text AS units` to preserve the exact decimal digits.

A global minimum, maximum or sum can be null even for a required column. A simple column grouping with required inputs and no aggregate filter gives a non-null result. Nullable inputs and filtered aggregates can still yield null. Unknown expression types leave the result descriptor unresolved.

The verifier resolves aliased `CASE` and `COALESCE` expressions in single-table reads and `RETURNING`. It also accepts these expressions as inputs to the supported aggregates. For example, with a required text code and a bigint quantity, this report gives a required text label and an optional integer.

```sql
SELECT COALESCE(product_description, code) AS label,
       CASE WHEN quantity > 0 THEN quantity END AS units
FROM products
```

Any non-null fallback makes `COALESCE` non-null. A missing `ELSE` or any nullable result branch makes `CASE` nullable. The verifier recognizes built-in integer, Boolean and text fields, simple literals and nested alternatives. Integer branches widen to the largest input type. An expression with only NULL alternatives resolves to nullable text.

In `COALESCE(product_description, $1)`, a text description requires a Terlan `String` fallback. In `CASE WHEN $2 THEN quantity ELSE $3 END`, the guard requires `Bool` and a bigint quantity requires an `Int` alternative. In a simple `CASE quantity WHEN $1 THEN …`, the direct comparison also requires an `Int`. The same checks apply inside supported aggregates and `RETURNING`. Parameters alone do not establish the result type. Branches without a known type, custom functions and unresolved conversions still require a live description.

Run the same analysis from the package root with the standalone executable.

```sh
verifier/target/debug/terlan-postgres-verify --analyze <<'JSON'
{"sql":"SELECT id FROM users WHERE active = $1 LIMIT 1","parameters":["Bool"]}
JSON
```

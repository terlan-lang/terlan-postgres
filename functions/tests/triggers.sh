#!/usr/bin/env bash
# Install only in the private cluster provided by with-test-db.
set -euo pipefail
work=${TERLAN_PG_TEST_DIR:?}
compiler=$TERLAN_ROOT/bin/terlc
std=$TERLAN_ROOT/std
"$compiler" --build --std "$std" --export inventory.Changes.valid --export inventory.Changes.removable \
    --export inventory.Changes.change --export inventory.Changes.changed --export inventory.Stock.reorder \
    "$work/changes.tlib" examples/Changes.terl examples/Stock.terl
if ./terlan-pg "$work/changes.tlib" changes "$work/missing" --trigger inventory.Changes.missing 2>"$work/error"; then
    echo "Expected unknown trigger rejection" >&2
    exit 1
fi
grep -q 'Unknown trigger export' "$work/error"
test ! -e "$work/missing"
"$compiler" --run --allow-process --std "$std" ../src/postgres/Functions.terl tests/Triggers.terls \
    -- "$PWD/terlan-pg" "$work/changes.tlib" "$work/changes"
psql -X -q -v ON_ERROR_STOP=1 -1 -c 'CREATE SCHEMA changes' -f "$work/changes/install.sql" -f examples/triggers.sql
psql -X -qAt -v ON_ERROR_STOP=1 -f tests/triggers.sql > "$work/trigger-rows"
diff -u - "$work/trigger-rows" <<'ROWS'
6
A|8|5
B|7|-5
B
A
ROWS
echo 'Terlan row trigger checks passed'

#!/usr/bin/env bash
# Called by tests/with-test-db in an isolated cluster.
set -euo pipefail
: "${TERLAN_PG_TEST_DIR:?Run through make -C functions check}"
work=$TERLAN_PG_TEST_DIR
bash tests/triggers.sh
compiler=$TERLAN_ROOT/bin/terlc
std=$TERLAN_ROOT/std
here=$PWD/tests

"$compiler" --build --std "$std" --export inventory.Stock.reorder --export inventory.Stock.label \
    "$work/stock.tlib" examples/Stock.terl
"$compiler" --run --allow-process --std "$std" ../src/postgres/Functions.terl tests/Generate.terls \
    -- "$PWD/terlan-pg" "$work/stock.tlib" "$work/stock"
"$compiler" --build --std "$std" --export inventory.Stock.label --export test.Scalars.echo \
    --export test.Scalars.enabled --export test.Scalars.rate --export test.Scalars.divide \
    "$work/scalars.tlib" examples/Stock.terl tests/Scalars.terl
./terlan-pg "$work/scalars.tlib" checks "$work/scalars"
if ./terlan-pg "$work/stock.tlib" 'bad.schema' "$work/rejected" 2>"$work/invalid"; then
    echo "Unexpected acceptance of a qualified schema" >&2
    exit 1
fi
grep -q 'identifier' "$work/invalid"
test ! -e "$work/rejected"
"$compiler" --build --std "$std" --export inventory.Stock.reorder --export test.Scalars.reorder \
    "$work/collision.tlib" examples/Stock.terl tests/Scalars.terl
if ./terlan-pg "$work/collision.tlib" inventory "$work/duplicate" 2>"$work/error"; then
    echo "Expected a duplicate SQL signature error" >&2
    exit 1
fi
grep -q 'Duplicate SQL signature' "$work/error"
test ! -e "$work/duplicate"
cd "$work"
psql -X -q -v ON_ERROR_STOP=1 -1 -c 'CREATE SCHEMA inventory; CREATE SCHEMA checks' \
    -f stock/install.sql -f scalars/install.sql
psql -X -qAt -v ON_ERROR_STOP=1 -f "$here/test.sql" > rows
cat rows
diff -u - rows <<'EXPECTED'
A|6|A order 6
B|0|B ready
A|0|A ready
B|0|B ready
t
λ'1 order 3
00ff7f|t|-2.5
5
EXPECTED
if psql -X -qAt -v ON_ERROR_STOP=1 -c 'SELECT checks.divide(42,0)' 2>"$work/trap"; then
    echo "Expected a Terlan runtime error" >&2
    exit 1
fi
grep -q 'Terlan function failed' "$work/trap"

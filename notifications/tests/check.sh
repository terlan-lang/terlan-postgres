#!/usr/bin/env bash
# Run from the repository root in an isolated with-test-db cluster.
set -euo pipefail
work=${TERLAN_PG_TEST_DIR:?}
[[ $PGHOST = "$work" ]]
export LISTENER_HELPER=$PWD/notifications/_build/terlan-pg-listen
export LISTENER_CONNECTION="host=$PGHOST port=$PGPORT user=$PGUSER dbname=postgres application_name=terlan_event_check"
export LISTENER_CHANNEL=inventory_changed
sql() { psql -X -qAt -v ON_ERROR_STOP=1 "$@"; }

# Wait for the backend's committed LISTEN, independent of stdout buffering.
ready() {
    local backend
    for _ in {1..200}; do
        backend=$(sql -c "SELECT pid FROM pg_stat_activity WHERE application_name = 'terlan_event_check'
                          AND state = 'idle' AND query LIKE 'LISTEN %'")
        if [[ $backend =~ ^[0-9]+$ && $backend != "$1" ]]; then
            echo "$backend"
            return
        fi
        kill -0 "$child" 2>/dev/null || break
        sleep 0.05
    done
    cat "$work/events" >&2
    echo "Expected a committed LISTEN" >&2
    return 1
}

if [[ $# == 0 ]]; then
    compiler=$TERLAN_ROOT/bin/terlc
    sources=(src/postgres/Notifications.terl notifications/tests/Receive.terls)
    env_grants=(--allow-environment LISTENER_HELPER
            --allow-environment LISTENER_CONNECTION --allow-environment LISTENER_CHANNEL)
    echo "Checking self-hosted source execution"
    bash "$0" "$compiler" --run --std "$TERLAN_ROOT/std" --allow-process "${env_grants[@]}" "${sources[@]}"
    echo "Checking self-hosted native execution"
    "$compiler" --build --target linux-x86_64-host --std "$TERLAN_ROOT/std" "$work/receive" "${sources[@]}"
    bash "$0" "$work/receive"
    if [[ -x $TERLAN_ROOT/bin/terlan-vm ]]; then
        echo "Checking saved VM execution"
        "$compiler" --build --std "$TERLAN_ROOT/std" "$work/receive.bin" "${sources[@]}"
        runner=$TERLAN_ROOT/bin/terlan-vm
        if "$runner" "$work/receive.bin" "${env_grants[@]}" > "$work/denied" 2>&1; then
            echo 'Listener ran without process permission' >&2
            exit 1
        fi
        grep -q 'process execution not granted' "$work/denied"
        bash "$0" "$runner" "$work/receive.bin" --allow-process "${env_grants[@]}"
    fi
    if [[ -n ${APP_TERLC:-} ]]; then
        echo "Checking additional application compiler"
        bash "$0" "$APP_TERLC" run notifications/tests/Receive.terls --out-dir "$work/app"
    fi
    exit 0
fi

sql -c 'UPDATE stock SET quantity = 8 WHERE quantity <> 8'
timeout 50 "$@" > "$work/events" &
child=$!
trap 'kill "$child" 2>/dev/null || true; wait "$child" 2>/dev/null || true' EXIT
first=$(ready 0)
sql -c "SELECT pg_terminate_backend($first)" | grep -qx t
second=$(ready "$first")
sender=$(sql <<'SQL'
SELECT pg_backend_pid();
BEGIN;
UPDATE stock SET quantity = 999;
ROLLBACK;
BEGIN;
UPDATE stock SET quantity = 12;
SAVEPOINT before_edit;
UPDATE stock SET quantity = 15;
ROLLBACK TO before_edit;
COMMIT;
NOTIFY inventory_changed, '';
DO $$ BEGIN
    PERFORM pg_notify('inventory_changed', repeat('λ', 3000) || chr(10) || 'end');
END $$;
NOTIFY inventory_changed, 'stop';
SQL
)
wait "$child"
trap - EXIT
# Compare exact callback order, including a multi-chunk UTF-8 payload.
{
    echo "ready $first"
    echo "disconnected $first"
    echo "ready $second"
    echo "inventory_changed $sender A:8->12"
    echo "inventory_changed $sender "
    printf "inventory_changed %s " "$sender"
    sql -c "SELECT repeat('λ', 3000)"
    echo end
    echo "inventory_changed $sender stop"
} > "$work/expected"
grep -qx closed "$work/events"
sed -n '/^ready /,/^inventory_changed [0-9]* stop$/p' "$work/events" > "$work/actual"
diff -u "$work/expected" "$work/actual"
test "$(sql -c "SELECT count(*) FROM pg_stat_activity WHERE application_name = 'terlan_event_check'")" = 0
echo 'Terlan callbacks, reconnect, rollback, UTF-8 and shutdown passed'

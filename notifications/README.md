# Receive PostgreSQL notifications in Terlan

[postgres.Notifications](../src/postgres/Notifications.terl) runs a callback
on the calling actor. One small libpq helper owns one dedicated PostgreSQL
session for the lifetime of the subscription. Other queries can use
`postgres.Driver` and its regular pool.

## Run the example

Install a C11 compiler, Make, pkg-config and libpq development headers.
The helper is independent of the server extension. Use the same self-hosted
Terlan checkout for the listener and trigger library. Build the compiler
and VM with `make build` in that checkout after updating process stream support.

From the package root, choose a database with the usual libpq environment
variables or a service definition. Use a protected password file for credentials.

```sh
make -C notifications
export TERLAN_ROOT="$(realpath ../terlan)"
export LISTENER_HELPER="$PWD/notifications/_build/terlan-pg-listen"
export LISTENER_CONNECTION="" LISTENER_CHANNEL=inventory_changed
"$TERLAN_ROOT/bin/terlc" --run --std "$TERLAN_ROOT/std" --allow-process \
    --allow-environment LISTENER_HELPER --allow-environment LISTENER_CONNECTION \
    --allow-environment LISTENER_CHANNEL \
    src/postgres/Notifications.terl notifications/tests/Receive.terls
```

In a second session connected to the same database, send these statements
as separate transactions. The example stops on `stop` and times out after
30 seconds. Only grant process execution to trusted code.

To build a standalone listener on Linux x86-64, use the same environment
variables and source files. The native executable inherits its environment.

```sh
"$TERLAN_ROOT/bin/terlc" --build --target linux-x86_64-host --std "$TERLAN_ROOT/std" \
    notifications/_build/receive src/postgres/Notifications.terl notifications/tests/Receive.terls
notifications/_build/receive
```

```sql
NOTIFY inventory_changed, 'A:8->12';
NOTIFY inventory_changed, 'stop';
```

With the [row trigger example](../functions/README.md#row-triggers) installed,
you can produce the first message by inserting a stock row with code A and
quantity 8 and then updating its quantity to 12.

## Subscription lifecycle

Create a `Subscription` with a trusted absolute `helper` path and one
case-sensitive `channel` of 1–63 UTF-8 bytes. The optional `connection`
accepts a PostgreSQL URI or libpq connection parameters. An empty value
uses libpq defaults. The helper receives the connection string on stdin.
The channel is quoted as a single identifier.

Call `listen(subscription, handle)` on an actor dedicated to this work.
The [example callback](tests/Receive.terls) receives an `Event` with
`kind`, `channel`, `pid` and `payload`. Return `Ok(true)` to continue,
`Ok(false)` to close, or `Err(reason)` to close and propagate the failure.

| Event kind | Meaning |
| --- | --- |
| `ListenerReady` | LISTEN has committed. The PID belongs to this listener. Reconcile durable state now. |
| `Notification` | The PID belongs to the sender. The payload is a UTF-8 string and may be empty. |
| `ListenerDisconnected` | The previous session ended. The helper retries the connection and subscribes again. |

Connection failure on startup and failed subscriptions return an error.
After losing a session, the helper allows five connection attempts with
delays of one through five seconds. The process stream has a default
six-hour deadline and a cumulative 16 MiB output limit. Set `timeout_ms`
for a shorter lifetime. Supervise the actor and restart on failure or
resource limits if continuous service is required.

PostgreSQL delivers notifications at commit. A rollback discards them.
Disconnected clients can miss messages and identical notifications can
coalesce in a transaction. Store durable work in a table and use the
channel to wake a consumer. Keep sensitive data out of payloads and
validate them before acting on them. See PostgreSQL's
[LISTEN](https://www.postgresql.org/docs/current/sql-listen.html) and
[NOTIFY](https://www.postgresql.org/docs/current/sql-notify.html) documentation.

## Integration test

Follow the [server build instructions](../functions/README.md) first.

```sh
make -C functions check-events
```

The check runs the Terlan source, a native executable and, when available,
the saved image with `bin/terlan-vm`. The VM must refuse to start the
listener without an explicit process grant. Optionally set `APP_TERLC` to
also test a separate application compiler with the `terlc run` interface.

The check uses a private cluster. It terminates the first listening session,
waits for resubscription, exercises trigger delivery across a rollback and
a savepoint, and checks empty and multi-chunk UTF-8 payloads and shutdown.

/* One actor owns one connection. Only framed events go to stdout. */
#define _POSIX_C_SOURCE 200809L
#include <arpa/inet.h>
#include <errno.h>
#include <libpq-fe.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

enum { READY = 1, RECEIVED = 2, DISCONNECTED = 3 };

/* libpq can deliver server shutdown as a notice before socket EOF.
 * Only the helper's terminal failures belong on the error pipe. */
static void ignore_notice(void *context, const char *message) {
    (void)context;
    (void)message;
}

/* Network-order tag, backend PID, payload byte count, then UTF-8 bytes.
 * A payload may contain newlines and span arbitrarily many pipe reads. */
static void event(unsigned tag, int pid, const char *payload) {
    size_t n = strlen(payload);
    uint32_t header[] = {htonl(tag), htonl(pid), htonl(n)};
    if (n > 65535 || fwrite(header, sizeof header, 1, stdout) != 1 ||
        fwrite(payload, 1, n, stdout) != n || fflush(stdout))
        exit(EXIT_FAILURE);
}

static int subscribe(PGconn *db, const char *channel) {
    if (PQsetClientEncoding(db, "UTF8") != 0) return 0;
    char *quoted = PQescapeIdentifier(db, channel, strlen(channel));
    if (!quoted) return 0;
    char sql[160];
    int n = snprintf(sql, sizeof sql, "LISTEN %s", quoted);
    PQfreemem(quoted);
    if (n < 0 || (size_t)n >= sizeof sql) return 0;
    PGresult *result = PQexec(db, sql);
    int ok = PQresultStatus(result) == PGRES_COMMAND_OK;
    PQclear(result);
    return ok;
}

static void receive_events(PGconn *db) {
    struct pollfd fd = { .fd = PQsocket(db), .events = POLLIN };
    if (fd.fd < 0) return;
    for (;;) {
        PGnotify *message;
        while ((message = PQnotifies(db))) {
            event(RECEIVED, message->be_pid, message->extra);
            PQfreemem(message);
        }
        int status = poll(&fd, 1, -1);
        if (status < 0 && errno == EINTR) continue;
        if (status < 0 || (fd.revents & POLLNVAL) || !PQconsumeInput(db)) return;
        if (PQstatus(db) != CONNECTION_OK) return;
    }
}

int main(int argc, char **argv) {
    if (argc != 2 || !*argv[1] || strlen(argv[1]) > 63) {
        fputs("Expected one channel of 1 to 63 UTF-8 bytes\n", stderr);
        return 2;
    }
    /* Read connection settings privately. Never echo libpq errors containing
     * portions of the connection string to the caller. */
    char dsn[65537];
    size_t n = fread(dsn, 1, sizeof dsn, stdin);
    if (ferror(stdin) || n == sizeof dsn || memchr(dsn, 0, n)) return 2;
    dsn[n] = 0;
    const char *keys[] = {"connect_timeout", "dbname", NULL};
    const char *values[] = {"5", dsn, NULL};
    unsigned retries = 0;
    for (;;) {
        if (retries) sleep(retries);
        PGconn *db = PQconnectdbParams(keys, values, 1);
        if (PQstatus(db) != CONNECTION_OK) {
            PQfinish(db);
            if (!retries || retries >= 5) {
                fputs("Could not connect PostgreSQL listener\n", stderr);
                return 1;
            }
            retries++;
            continue;
        }
        PQsetNoticeProcessor(db, ignore_notice, NULL);
        if (!subscribe(db, argv[1])) {
            PQfinish(db);
            fputs("Could not subscribe to PostgreSQL channel\n", stderr);
            return 1;
        }
        int pid = PQbackendPID(db);
        event(READY, pid, "");
        receive_events(db);
        PQfinish(db);
        event(DISCONNECTED, pid, "");
        retries = 1;
    }
}

# depfloy-queue (Laravel Rust)

Lets Depfloy show the queues of a [Laravel Rust](https://laravel.com/rust/docs) app: how many jobs
are waiting, and how each job attempt ended. Works with `laravel-rust` 0.2 (tested with 0.2.0 and
Rust 1.99.1).

## Install

```shell
cargo add depfloy-queue
```

Register the provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(depfloy_queue::DepfloyQueueServiceProvider);
    })
    // ... your existing calls
```

An app without a database (no `database-*` feature of `laravel-rust`) needs
`cargo add depfloy-queue --no-default-features`; the default `database` feature does not compile
there. `depfloy:queue-failed` then answers that failed jobs cannot be listed.

Deploy. Nothing else is configured in the app; Depfloy sets the environment variables below.

## What it adds

- A console command, `depfloy:queue-stats`. `--once` prints one JSON line with the pending,
  delayed and reserved counts and the age of the oldest pending job; `--interval=N` prints one
  every N seconds until stopped. It reads the default connection's default queue, plus the
  queues in `DEPFLOY_QUEUE_WATCH` or `--queues` (`connection:queue,connection:queue`).
- A console command, `depfloy:queue-failed`, that lists, shows, retries and forgets failed jobs. See
  below.
- A job listener. After every job attempt the worker process sends one datagram to the unix socket
  in `DEPFLOY_QUEUE_SOCKET`. When that variable is not set, the listener does nothing. The send never
  waits: if the socket is missing or full, the event is dropped and the job carries on.

## The failed jobs command

```shell
app depfloy:queue-failed list --limit=50 --job=app::jobs::SendInvoice --since=1764950400
app depfloy:queue-failed show <id> [--payload]
app depfloy:queue-failed retry <id> <id>
app depfloy:queue-failed forget --job=app::jobs::SendInvoice
```

It runs only when someone calls it, and prints one JSON line
(`tests/e2e/schema/failed-v1.schema.json`).

- `list` is newest first and takes `--limit` (1-200, default 50), `--before` (the `next` value of
  the previous page), `--job`, `--queue`, `--connection`, `--since` and `--until` (unix seconds,
  inclusive). It never prints the error text or the payload.
- `show` adds the error text as `message` (up to 4 KB). The payload (up to 64 KB) comes only with
  `--payload`.
- `exception` and `trace` are always `null`: Laravel Rust stores only the error's text with a failed
  job, not its type or a stack trace.
- `retry` starts the app's own `queue:retry` as a child process, which puts each job on its own
  connection and queue and then deletes the record. A job that was not queued keeps its record and
  is reported in `failed`; run `queue:retry` by hand to see the reason. Connections that hold no
  jobs (`sync`, `null`, `discard`) are refused.
- `--job` with `retry` or `forget` handles up to 1000 jobs per call, oldest first; `"more": true`
  means some are left.
- Ids that do not exist are returned in `missing`. Wrong arguments, an unknown id in `show` and an
  unreachable database print `{"type":"error"}` and exit with 1.

When the app discards failed jobs, `list` answers `"supported": false`.

## What is sent

Every message carries the protocol version, a unix timestamp and `runtime: "rust"`.

Per job attempt: connection, queue, job name (cut to 255 characters), outcome (`succeeded`,
`failed`, `released`, `discarded`), duration in ms, attempt number, process id and, for a job that
failed for good, the error's type name (for example `app::jobs::PaymentDeclined`).

Per snapshot: this crate's version, the `laravel-rust` version, and for each queue the connection,
driver, queue name, the three counts, the oldest pending job's age, and whether the counts are
estimates (SQS). A queue that can't be measured gets a short fixed reason (`timed out`,
`driver error`, ...) instead; the driver's own error text goes to stderr only.

## What is never sent

Job payloads, job fields or arguments, error messages, stack traces, and anything from `.env`.
Error types are reported only for jobs that failed for good; retried attempts carry no error.
This is about snapshots and datagrams: `depfloy:queue-failed show` prints one job's error text, and
its payload with `--payload`, to whoever runs it.

Everything goes to a local unix socket or to stdout of a process Depfloy runs on the same server.
This crate makes no network calls.

## Known limits

- Laravel Rust does not report when a job became available or how much memory it used, so wait time
  and memory are not sent.
- Jobs on the `sync` connection, `dispatch_sync`, and jobs whose payload cannot be decoded produce
  no events (the framework emits none).
- Unix only: on Windows the crate compiles but sends nothing (not tested).
- SQS queues report estimated counts and no oldest-job age. This path is not covered by the
  end-to-end test.
- `sync`, `null`, `discard` and `cloud` connections are always reported as `supported: false`
  ("driver keeps no jobs"), whatever the framework's size query returns.
- Names are cut to the protocol's limits (wire protocol v1, revision 3): connection 64 characters,
  driver 32, queue, job and error type 255, version strings 64. The JSON Schema the E2E checks
  against (`tests/e2e/schema/`) is a copy of the canonical one in `depfloy-queue-php`.

## Testing

`tests/e2e/run.sh` builds a real Laravel Rust app in Docker with this crate installed, runs it
against SQLite and Redis (the failed jobs command also against PostgreSQL and MySQL), and writes a log to `tests/e2e/results/`. See
`tests/e2e/FAILURE-MODES.md` for what it checks. `tests/e2e/run.sh --purge` removes the cache
volumes and image it keeps between runs.

## License

MIT

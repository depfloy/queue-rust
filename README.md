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

Deploy. Nothing else is configured in the app; Depfloy sets the environment variables below.

## What it adds

- A console command, `depfloy:queue-stats`. `--once` prints one JSON line with the pending,
  delayed and reserved counts and the age of the oldest pending job; `--interval=N` prints one
  every N seconds until stopped. It reads the default connection's default queue, plus the
  queues in `DEPFLOY_QUEUE_WATCH` or `--queues` (`connection:queue,connection:queue`).
- A job listener. After every job attempt the worker process sends one datagram to the unix socket
  in `DEPFLOY_QUEUE_SOCKET`. When that variable is not set, the listener does nothing. The send never
  waits: if the socket is missing or full, the event is dropped and the job carries on.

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
against SQLite and Redis, and writes a log to `tests/e2e/results/`. See
`tests/e2e/FAILURE-MODES.md` for what it checks. `tests/e2e/run.sh --purge` removes the cache
volumes and image it keeps between runs.

## License

MIT

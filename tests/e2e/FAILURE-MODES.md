# Failure modes — depfloy-queue (Rust layer)

Written before the E2E script and before the crate code. Each line names a way the layer can be
wrong and the check in `tests/e2e/run.sh` that catches it (check ids are printed in the result
log). "Not covered" means the E2E does not exercise it, and why.

Contract: wire protocol v1 §1 (snapshot command) and §2 (job datagrams). Schema: `schema/v1.schema.json`,
a verbatim copy of `depfloy-queue-php/protocol/v1.schema.json` (see `schema/SOURCE.txt`).

## Integration with the framework

| # | Failure | Check |
| -- | -- | -- |
| F1 | Crate does not compile against the pinned `laravel-rust` version (API drift in a 0.x release), or only compiles because the app happens to enable extra framework features. | crate checked alone with `default-features = false` (no warnings allowed), then the app build; the run stops with a non-zero exit |
| F2 | The one-line registration (`providers.add(DepfloyQueueServiceProvider)`) does not register the command, so `depfloy:queue-stats` is unknown. | `S1` exit code 0 and one line |
| F3 | The listener is not registered, so no datagram is ever sent. | `W1` datagram count |
| F4 | Registering the provider breaks the app (another command, `migrate`, or `queue:work` fails). | `migrate` and every worker run must exit 0 |

## Snapshot command (§1)

| # | Failure | Check |
| -- | -- | -- |
| S-a | `--once` prints more or fewer than one protocol line, or does not exit 0. | `S1` |
| S-b | Line is not valid JSON or does not match the schema (`v`, `type`, `ts`, `runtime:"rust"`, `layer_version`, `framework_version`, `queues[]`). | `S1` schema validation |
| S-c | Counts wrong: delayed jobs counted as pending, or pending excludes nothing. | `S2` database: exact `pending`/`delayed`/`reserved` |
| S-d | Same on Redis (different driver, Lua script). | `S3` redis: exact counts |
| S-e | `oldest_pending_age_ms` missing, wrong unit (seconds instead of ms), negative, or not `null` on an empty queue. | `S2`/`S3` lower and upper bound; `S4` empty queue → `null` |
| S-f | Default watch list wrong: probes every configured connection (sqs/redis on a database app) instead of default connection's default queue + `DEPFLOY_QUEUE_WATCH`. | `S2` exact row set |
| S-g | `DEPFLOY_QUEUE_WATCH` / `--queues` parsing: `conn:queue`, bare `queue` (= default connection), whitespace, duplicates. | `S3` (env), `S5` (`--queues` with bare name and duplicate) |
| S-h | An undefined connection or a broken backend kills the command instead of yielding one `supported:false` row. | `S6` (undefined connection + Redis at an unreachable host; Redis on a closed port → `driver error`, message only on stderr) |
| S-i | `sync`/`discard` reported as `supported:true` with zero counts (looks like an empty queue, hides that nothing is measurable). | `S6` `sync:default` → `supported:false` |
| S-j | `supported:false` rows carry counts. | schema (`not required pending`) |
| S-k | `--interval=N` prints once then exits, prints at the wrong rate, or does not exit 0 on SIGTERM/SIGINT. | `S7` (≥2 lines, SIGTERM → exit 0 within 5 s), `S8` SIGINT |
| S-l | Diagnostics or framework log lines written to stdout in place of protocol lines (stdout must be protocol-only from the layer's side). | `S1`: every stdout line is a snapshot object |
| S-m | `approximate` set on non-SQS drivers. | `S2`/`S3` assert absent or false |
| S-n | Snapshot blocks forever on a dead backend (no timeout), so `--interval` stalls. | `S6` must finish within 20 s |
| S-o | `DEPFLOY_QUEUE_WATCH` only honoured from the process environment, not from the app's `.env` (or the reverse). | `S3` sets it in `.env`; `S5` passes `--queues`; `W8` sets the socket in `.env`, the other W checks in the process env |
| S-p | stdout closed by the reader (manager restarted) → `println!` panics instead of a clean exit. | `S9` `--interval=1` piped into a reader that exits; command must exit (not hang) without `panicked` |
| S-q | `reason` leaks a connection URL / credentials from a driver error. | `S6`: `reason` does not contain `redis://` or the host |

SQS / Laravel Cloud (`approximate:true`, `oldest_pending_age_ms:null`): **not covered** — needs AWS
or a local SQS emulator; mapped from `QueueSizes.approximate` directly, reported as unverified.

## Job datagrams (§2)

| # | Failure | Check |
| -- | -- | -- |
| D-a | No datagram per attempt, or more than one per attempt. | `W1` exact counts per job and attempt |
| D-b | Outcome mapping wrong: Succeeded→`succeeded`, Failed→`failed`, Released/Retrying→`released`, Deleted/Debounced/MissingModels→`discarded`. | `W1`: succeeded, retried-then-succeeded (`released` then `succeeded`), permanently failed (`released` then `failed`), self-release (`released`), self-delete (`discarded`) |
| D-c | `attempt` 0-based or wrong on retries. | `W1` attempt 1 then 2 |
| D-d | `exception` missing on permanent failure, or carries the error **message** instead of the type. | `W1` `failed` row has a non-empty type name, no message marker |
| D-e | Payload, job arguments or error message leak into the datagram. | `W2` marker strings from payload and error never appear in any datagram; no `payload`/`data`/`args`/`message` key |
| D-f | `wait_ms` / `memory_peak_bytes` present (contract: omit for Rust). | `W2` |
| D-g | `connection`, `queue`, `job`, `runtime`, `pid`, `ts`, `duration_ms` wrong or missing. | `W1` values; `pid` equals the worker's pid; schema |
| D-h | Datagram > 4096 bytes or `job` > 255 chars (very long job names). | `W3` job with a 300-character name → `job` length 255, datagram ≤ 4096 |
| D-i | Truncation splits a multi-byte UTF-8 character → invalid JSON. | `W3` name contains multi-byte characters around the cut |
| D-j | `DEPFLOY_QUEUE_SOCKET` unset or empty: layer errors, logs per job, or the job fails. | `W4` jobs run (side-effect file), no `depfloy` text in worker output |
| D-k | Socket path missing: job delayed, failed or panicked. | `W5` all jobs run, worker exit 0, bounded time |
| D-l | Socket exists but nobody bound (connection refused). | `W6` stale socket file |
| D-m | Receiver bound but not reading (buffer full): a blocking send would hang the worker forever. | `W7` 300 jobs with a non-reading receiver, all run within the time limit; afterwards the receiver drains its queue and must hold more than 0 and fewer than 300 datagrams (proves sends happened and overflow was dropped, so the check cannot pass vacuously) |
| D-n | Path is not a socket (regular file / directory). | `W6` regular file |
| D-o | Event emitted on the Redis connection has the wrong `connection` value. | `W8` redis worker run |
| D-p | `failed` datagram lacks the exception type because `JobFailed` and `JobProcessed` arrive in a different order than assumed (stash keyed by job id + attempt). | `W1` |
| D-q | Stash for exception types grows without bound (memory leak in a long-lived worker) when a `JobFailed` is not followed by `JobProcessed`. | **Not covered by E2E** (needs a settle error); bounded by construction (capped map), reviewed in code |
| D-r | Listener panics (e.g. poisoned mutex, unwrap) → framework reports a panic for every job. | `W1`–`W8` worker stderr has no `panicked` |
| D-s | Socket opened once and cached across a manager restart (socket file replaced) → sends go to a dead inode forever. | `W9` receiver restarted mid-run (socket removed and re-created), later datagrams still arrive |
| D-t | Unreadable payloads emit nothing. | **Known gap in the contract**, not tested |
| D-u | `sync` connection / `dispatch_sync` emit no events. | Framework behaviour, documented, not tested |

## Failed jobs command (`depfloy:queue-failed`)

Laravel Rust 0.2.0 stores one text per failed job (`error.to_string()`): no type name, no trace.
Its failed job store and `QueueManager::push` are private, so this crate reads the table through the
public query builder and retries by running the app's own `queue:retry`.

| # | Failure | Check |
| -- | -- | -- |
| Q-a | The error text or the payload leaks into `list`, for example by filling `exception` from the text. | `Q9` markers absent from every `list` line; the schema forbids extra keys; `exception` is `null` |
| Q-b | Paging skips or repeats a job when rows are added or removed between two pages. | `Q3` a new failure and a delete of the cursor's own job between pages |
| Q-c | A filter is ignored or applied after paging; `--job` matches a prefix, another case (the builder's `contains` ignores case), or text in the payload. | `Q2` each filter, all together, prefix, lower case, payload marker |
| Q-d | `list` or `--job` reads every payload; a large table exhausts memory. | `Q8` 20,000 rows with 20 KB payloads, peak RSS under 150 MB |
| Q-e | `failed_at`, `--since`, `--until` in the wrong unit or timezone, boundaries exclusive. | `Q1`, `Q2` with `TZ=Asia/Tokyo` |
| Q-f | `show` prints the payload without `--payload`; long values cut inside a character. | `Q4` |
| Q-g | `queue:retry` is started with the wrong binary, directory or environment, or its text reaches our stdout. | `Q5` retry works and stdout is one JSON line |
| Q-h | `queue:retry` fails for some ids and only says so in text: a job reported as done that was not queued. | `Q6` unreachable Redis and an unreadable payload: the record is still there, so it is in `failed` |
| Q-i | A retried job that fails again at once has a new record with the same id and looks "not retried". | `Q5` retry with a worker running: compared by row number, reported as done |
| Q-j | Retry on `sync` runs the job inside the command, on `discard` drops it; the record is deleted either way. | `Q6` refused, record kept |
| Q-k | Unknown id reported as done; the same id twice queued twice; wrong connection or queue. | `Q5` |
| Q-l | Bulk is unbounded, or `--job=`, `all`, or no target acts on everything. | `Q7` arguments, `Q8` 1,001 rows |
| Q-m | Bad arguments answered with clap's text and exit 2. | `Q7` JSON for unknown options and missing values too: the command parses its own arguments |
| Q-n | Failed jobs are discarded: reported as empty. | `Q10` app configured with `FailedJobs::Discard` |
| Q-o | Store down: driver text with host or path in the output, or an empty list. | `Q10` missing table and a corrupt database file at a marked path |
| Q-p | The `database` feature this command needs breaks an app built without it. | `F1` the crate also compiles with `--no-default-features`. Running such an app is **not covered** |
| Q-q | SQL differs on PostgreSQL or MySQL. | **not covered**: the E2E app is built for SQLite; the queries use the framework's builder plus `substr()` |

## E2E harness itself

| # | Failure | Check |
| -- | -- | -- |
| H1 | Left-over containers/networks/temp files from a previous run make the next run pass or fail spuriously. | `run.sh` removes everything it created on exit (trap) and uses a unique run id |
| H2 | A check fails but the script exits 0. | every check increments a failure counter; exit code = failures > 0 |
| H3 | Timing flakiness on the age bounds. | lower bound from a measured 3 s sleep (≥ 2000 ms, created_at may be whole seconds), upper bound = elapsed since dispatch + 2 s |
| H4 | The checks pass vacuously (e.g. they would also pass with the layer not installed). | `run.sh --control` runs the same script without the provider line and must exit non-zero, with S and W checks failing |
| H5 | Waiting on a fixed sleep instead of the expected datagram count hides a slow or missing event. | worker runs wait until the expected count arrives (hard timeout), then 1–2 s more to catch extra datagrams; exact counts are asserted |

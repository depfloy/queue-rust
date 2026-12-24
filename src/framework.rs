//! The only module that names Laravel Rust APIs.
//!
//! `laravel-rust` is pre-1.0 and may rename things in any minor release, so every framework type,
//! function, macro and event this crate uses is in this file. The rest of the crate (`failed`,
//! `protocol`, `sender`, `watch`) is plain Rust. Tested against laravel-rust 0.2.0.
//!
//! Framework facts this module relies on (laravel-rust 0.2.0):
//! - `ServiceProvider::config` gets the app's `Env` (process environment plus `.env`), so the two
//!   variables below are read there, not from `std::env`.
//! - The queue worker dispatches `JobFailed` (permanent failure only, carries the error) and then
//!   `JobProcessed` (every attempt, carries outcome and duration) in the job's task, awaiting each
//!   listener. The error's type is kept from the first and attached to the second.
//! - `QueueManager::sizes` returns all-zero sizes for `sync`/`discard`, `None` for drivers that
//!   can't count, and estimates (`approximate`) on SQS.
//! - The failed job store and `QueueManager::push` are private. `failed_jobs` has the columns id,
//!   job_id, connection, queue, payload, error and failed_at; `queue:retry` pushes a job and then
//!   deletes its row. This module reads the table and runs the app's own `queue:retry`.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use laravel::config::{Config, Env};
use laravel::console::{Console, clap};
use laravel::container::{Inject, Registrar};
use laravel::event::Event;
use laravel::foundation::ServiceProvider;
use laravel::queue::events::{JobFailed, JobOutcome, JobProcessed};
use laravel::queue::{JobId, QueueManager, QueueSizes};
use laravel::time::Timestamp;

use crate::failed::{self, Filter, Record, Row, Store, Unavailable};
use crate::protocol::{Counts, JobEvent, Outcome, Snapshot, SnapshotRow};
use crate::sender;
use crate::watch::{self, Target};

/// Path of the manager's datagram socket. Unset or empty: the listener does nothing.
const SOCKET_ENV: &str = "DEPFLOY_QUEUE_SOCKET";
/// Extra queues for the snapshot, `conn:queue,...`.
const WATCH_ENV: &str = "DEPFLOY_QUEUE_WATCH";
/// Upper bound for one queue's size query, so a dead backend can't stall `--interval`.
const SIZES_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for error types kept between `JobFailed` and `JobProcessed`.
const MAX_PENDING_FAILURES: usize = 1024;

/// Registers the `depfloy:queue-stats` and `depfloy:queue-failed` commands and the job listeners.
///
/// ```ignore
/// laravel::Application::configure()
///     .with_providers(|providers| {
///         providers.add(depfloy_queue::DepfloyQueueServiceProvider);
///     })
/// ```
pub struct DepfloyQueueServiceProvider;

#[derive(Debug, Clone, Default)]
struct Settings {
    socket: Option<String>,
    watch: Option<String>,
}

impl ServiceProvider for DepfloyQueueServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(Settings {
            socket: env.get::<String>(SOCKET_ENV),
            watch: env.get::<String>(WATCH_ENV),
        });
    }

    fn register(&self, app: &mut Registrar) {
        app.commands().add::<QueueStats>().add::<QueueFailed>();
        app.events().listen(on_job_failed).listen(on_job_processed);
    }
}

fn socket_path() -> Option<String> {
    laravel::config()
        .get::<Settings>()
        .and_then(|settings| settings.socket.clone())
}

// ---------------------------------------------------------------------------------------------
// §2 job events
// ---------------------------------------------------------------------------------------------

type FailureKey = (JobId, u32);

static FAILURES: LazyLock<Mutex<HashMap<FailureKey, &'static str>>> = LazyLock::new(Mutex::default);

fn failures() -> std::sync::MutexGuard<'static, HashMap<FailureKey, &'static str>> {
    FAILURES.lock().unwrap_or_else(PoisonError::into_inner)
}

async fn on_job_failed(event: Event<JobFailed>) {
    if socket_path().is_none() {
        return;
    }
    let mut pending = failures();
    if pending.len() >= MAX_PENDING_FAILURES {
        // Only reachable if JobProcessed stopped following JobFailed; never grow without bound.
        pending.clear();
    }
    pending.insert((event.job.id, event.job.attempt), event.error.type_name());
}

async fn on_job_processed(event: Event<JobProcessed>) {
    let Some(path) = socket_path() else {
        return;
    };
    let exception = failures().remove(&(event.job.id, event.job.attempt));
    let Some(outcome) = outcome(event.outcome) else {
        return;
    };
    let duration_ms = u64::try_from(event.duration.as_millis()).unwrap_or(u64::MAX);
    let datagram = JobEvent::new(
        &event.job.connection,
        &event.job.queue,
        &event.job.name,
        outcome,
        duration_ms,
        event.job.attempt,
        exception,
    );
    if let Some(bytes) = datagram.encode() {
        sender::send(Path::new(&path), &bytes);
    }
}

/// Protocol outcome for a framework outcome. `None` for a variant added after 0.2.0 (the enum is
/// `#[non_exhaustive]`): such an attempt is not reported rather than reported wrongly.
fn outcome(outcome: JobOutcome) -> Option<Outcome> {
    Some(match outcome {
        JobOutcome::Succeeded => Outcome::Succeeded,
        JobOutcome::Failed => Outcome::Failed,
        JobOutcome::Released | JobOutcome::Retrying => Outcome::Released,
        JobOutcome::Deleted | JobOutcome::Debounced | JobOutcome::MissingModels => Outcome::Discarded,
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------------
// §1 snapshot command
// ---------------------------------------------------------------------------------------------

/// Print queue sizes for the Depfloy queue manager, one JSON line per snapshot.
#[derive(clap::Parser)]
#[command(name = "depfloy:queue-stats")]
pub struct QueueStats {
    /// Print one snapshot and exit (the default when --interval is not given).
    #[arg(long)]
    once: bool,
    /// Print a snapshot every N seconds until SIGTERM or SIGINT.
    #[arg(long, value_name = "SECONDS")]
    interval: Option<u64>,
    /// More queues to watch, as connection:queue,connection:queue (a bare name uses the default
    /// connection).
    #[arg(long, value_name = "QUEUES")]
    queues: Option<String>,
}

#[laravel::console::command(long_running)]
impl QueueStats {
    async fn handle(self, manager: Inject<QueueManager>, console: &mut Console) -> laravel::Result<u8> {
        let config = laravel::config();
        let targets = targets(&manager, &config, self.queues.as_deref());
        let interval = match (self.once, self.interval) {
            (false, Some(seconds)) => Some(Duration::from_secs(seconds.max(1))),
            _ => None,
        };
        let Some(every) = interval else {
            let rows = snapshot(&manager, &config, &targets).await;
            print_snapshot(rows);
            return Ok(0);
        };

        let shutdown = console.trap_shutdown()?;
        loop {
            let rows = tokio::select! {
                rows = snapshot(&manager, &config, &targets) => rows,
                () = shutdown.wait() => return Ok(0),
            };
            if !print_snapshot(rows) {
                // The reader went away (manager stopped); nothing left to do.
                return Ok(0);
            }
            tokio::select! {
                () = shutdown.wait() => return Ok(0),
                () = tokio::time::sleep(every) => {}
            }
        }
    }
}

fn targets(manager: &QueueManager, config: &Config, flag: Option<&str>) -> Vec<Target> {
    let default_connection = manager.default_connection().to_owned();
    let default_queue = config
        .queue
        .connections
        .get(&default_connection)
        .map_or("default", |connection| connection.queue())
        .to_owned();
    let from_env = config
        .get::<Settings>()
        .and_then(|settings| settings.watch.as_deref())
        .map(|list| watch::parse(list, &default_connection))
        .unwrap_or_default();
    let from_flag = flag
        .map(|list| watch::parse(list, &default_connection))
        .unwrap_or_default();
    let default = Target {
        connection: default_connection,
        queue: default_queue,
    };

    watch::merge([vec![default], from_env, from_flag])
}

async fn snapshot(manager: &QueueManager, config: &Config, targets: &[Target]) -> Vec<SnapshotRow> {
    let mut rows = Vec::with_capacity(targets.len());
    for target in targets {
        rows.push(measure(manager, config, target).await);
    }
    rows
}

async fn measure(manager: &QueueManager, config: &Config, target: &Target) -> SnapshotRow {
    let (name, queue) = (target.connection.as_str(), target.queue.as_str());
    let Some(connection) = config.queue.connections.get(name) else {
        return SnapshotRow::unsupported(name, "unknown", queue, "connection not defined");
    };
    let driver = connection.driver();
    if crate::protocol::UNCOUNTABLE_DRIVERS.contains(&driver) {
        // The framework reports zeros here; a zero would read as "empty", not "not measurable".
        return SnapshotRow::unsupported(name, driver, queue, "driver keeps no jobs");
    }

    match tokio::time::timeout(SIZES_TIMEOUT, manager.sizes(name, queue)).await {
        Ok(Ok(Some(sizes))) => SnapshotRow::supported(name, driver, queue, counts(sizes)),
        Ok(Ok(None)) => SnapshotRow::unsupported(name, driver, queue, "driver has no depth query"),
        Ok(Err(error)) => {
            diagnostic(&format!("{name}:{queue}: {error}"));
            SnapshotRow::unsupported(name, driver, queue, "driver error")
        }
        Err(_) => {
            diagnostic(&format!("{name}:{queue}: no answer within {} s", SIZES_TIMEOUT.as_secs()));
            SnapshotRow::unsupported(name, driver, queue, "timed out")
        }
    }
}

fn counts(sizes: QueueSizes) -> Counts {
    let oldest_pending_age_ms = sizes
        .oldest_pending
        .filter(|_| sizes.pending > 0)
        .map(|since| {
            let age = Timestamp::now().as_millisecond() - since.as_millisecond();
            u64::try_from(age).unwrap_or(0)
        });

    Counts {
        pending: sizes.pending,
        delayed: sizes.delayed,
        reserved: sizes.reserved,
        oldest_pending_age_ms,
        approximate: sizes.approximate,
    }
}

/// Writes one protocol line to stdout. Returns `false` when stdout is closed.
fn print_snapshot(rows: Vec<SnapshotRow>) -> bool {
    let Ok(line) = serde_json::to_string(&Snapshot::new(laravel::VERSION, rows)) else {
        return true;
    };
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{line}").and_then(|()| stdout.flush()).is_ok()
}

/// Diagnostics go to stderr only; stdout carries protocol lines.
fn diagnostic(message: &str) {
    let _ = writeln!(std::io::stderr(), "depfloy:queue-stats: {message}");
}

// ---------------------------------------------------------------------------------------------
// Failed jobs command
// ---------------------------------------------------------------------------------------------

/// List, show, retry or forget failed jobs for Depfloy, as one JSON line.
///
/// list [--limit=50] [--before=CURSOR] [--job=NAME] [--queue=NAME] [--connection=NAME]
/// [--since=UNIX] [--until=UNIX]; show ID [--payload]; retry ID... or --job=NAME;
/// forget ID... or --job=NAME
#[derive(clap::Parser)]
#[command(name = "depfloy:queue-failed")]
pub struct QueueFailed {
    /// The action, its ids and its options.
    // Taken raw and parsed in `failed`, so that a mistake is answered with JSON and not clap's text.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ACTION")]
    arguments: Vec<String>,
}

#[laravel::console::command]
impl QueueFailed {
    async fn handle(self) -> laravel::Result<u8> {
        // The console's own options land in the raw list when they come after the action.
        let arguments: Vec<String> = self
            .arguments
            .into_iter()
            .filter(|argument| !matches!(argument.as_str(), "--no-interaction" | "-n" | "--quiet" | "-q"))
            .collect();
        let reply = failed::run(&FailedTable::new(), &arguments).await;
        if let Ok(line) = serde_json::to_string(&reply) {
            let mut stdout = std::io::stdout().lock();
            let _ = writeln!(stdout, "{line}").and_then(|()| stdout.flush());
        }

        Ok(reply.exit_code())
    }
}

/// Why this connection can't take a job back, if it can't.
#[cfg(feature = "database")]
fn connection_refusal(name: &str) -> Option<&'static str> {
    let config = laravel::config();
    let Some(connection) = config.queue.connections.get(name) else {
        return Some("connection is not configured");
    };
    // `queue:retry` runs a sync job inside the command and drops a discarded one.
    matches!(connection.driver(), "sync" | "null" | "discard").then_some("connection keeps no jobs")
}

#[cfg(feature = "database")]
use database::FailedTable;

#[cfg(feature = "database")]
mod database {
    use laravel::config::queue::FailedJobs;
    use laravel::db::{self, Builder, col};
    use laravel::time::Timestamp;

    use super::{Filter, Record, Row, Store, Unavailable, connection_refusal, failed};

    /// Characters of a payload that surely hold its version, id and job name. The same number is
    /// written out in the query of `scan`: PostgreSQL has no `substr` for a bound `bigint`.
    const HEAD_CHARS: usize = 1024;

    /// The table `config.queue.failed` names, or `None` when failed jobs are discarded.
    pub(super) struct FailedTable(Option<Place>);

    struct Place {
        connection: Option<String>,
        table: String,
    }

    impl FailedTable {
        pub(super) fn new() -> Self {
            Self(match &laravel::config().queue.failed {
                FailedJobs::Database(jobs) => Some(Place {
                    connection: jobs.connection.clone(),
                    table: jobs.table.clone(),
                }),
                _ => None,
            })
        }

        /// Reads go to the primary: a replica may not have a row that was just written or deleted.
        fn query(&self) -> Result<Builder, Unavailable> {
            let place = self.0.as_ref().ok_or(Unavailable)?;
            let connection = match &place.connection {
                Some(name) => db::connection(name),
                None => db::default_connection(),
            };

            Ok(connection.map_err(unavailable)?.table(place.table.as_str()).use_write_connection())
        }
    }

    /// Only the error's type goes to stderr: its text can hold hosts, paths and SQL.
    fn unavailable(error: laravel::Error) -> Unavailable {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "depfloy:queue-failed: {}", error.type_name());
        Unavailable
    }

    impl Store for FailedTable {
        fn unsupported(&self) -> Option<&'static str> {
            self.0.is_none().then_some(failed::NOT_KEPT)
        }

        async fn scan(
            &self,
            filter: &Filter,
            after: Option<i64>,
            newest_first: bool,
            limit: usize,
        ) -> Result<Vec<Row>, Unavailable> {
            let id = || col("id");
            let second = |unix: i64| Timestamp::from_second(unix).unwrap_or(Timestamp::MAX);
            let query = self
                .query()?
                .select(["id", "job_id", "connection", "queue", "failed_at"])
                .add_select([db::raw!("substr(payload, 1, 1024)").alias("payload_head")])
                .filter(after.map(|row| if newest_first { id().lt(row) } else { id().gt(row) }))
                .filter(filter.queue.as_deref().map(|queue| col("queue").eq(queue)))
                .filter(filter.connection.as_deref().map(|name| col("connection").eq(name)))
                .filter(filter.since.map(|since| col("failed_at").ge(second(since))))
                // failed_at can hold fractions of the last second.
                .filter(filter.until.map(|until| col("failed_at").lt(second(until.saturating_add(1)))))
                .filter(filter.job.as_deref().map(|job| {
                    // Without the closing quote, because a listed name may be a cut one.
                    let name = serde_json::to_string(job).unwrap_or_default();
                    col("payload").contains(name.strip_suffix('"').unwrap_or(&name))
                }))
                .order_by(if newest_first { id().desc() } else { id().asc() })
                .limit(limit as u64);
            let rows: Vec<(i64, String, String, String, Timestamp, String)> =
                query.get().await.map_err(unavailable)?;

            let mut found = Vec::with_capacity(rows.len());
            for (row, id, connection, queue, failed_at, head) in rows {
                let job = match failed::payload_head_job(&head) {
                    Some(job) => Some(job),
                    None if head.chars().count() < HEAD_CHARS => failed::payload_job(&head),
                    // Written in another key order: read this one payload.
                    None => {
                        let payload: Option<String> = self
                            .query()?
                            .filter(col("id").eq(row))
                            .value("payload")
                            .await
                            .map_err(unavailable)?;
                        payload.as_deref().and_then(failed::payload_job)
                    }
                };
                found.push(Row {
                    row,
                    id,
                    job,
                    connection,
                    queue,
                    failed_at: failed_at.as_second(),
                });
            }

            Ok(found)
        }

        async fn find(&self, id: &str) -> Result<Option<Record>, Unavailable> {
            let found: Option<(i64, String, String, String, Timestamp, String, String)> = self
                .query()?
                .select(["id", "job_id", "connection", "queue", "failed_at", "payload", "error"])
                .filter(col("job_id").eq(id))
                .first()
                .await
                .map_err(unavailable)?;

            // MySQL compares text without case and trailing spaces.
            Ok(found.filter(|found| found.1 == id).map(
                |(row, id, connection, queue, failed_at, payload, error)| Record {
                    row: Row {
                        row,
                        id,
                        job: failed::payload_job(&payload),
                        connection,
                        queue,
                        failed_at: failed_at.as_second(),
                    },
                    payload,
                    error,
                },
            ))
        }

        async fn forget(&self, id: &str) -> Result<bool, Unavailable> {
            let deleted = self
                .query()?
                .filter(col("job_id").eq(id))
                .delete()
                .await
                .map_err(unavailable)?;

            Ok(deleted > 0)
        }

        fn refusal(&self, record: &Record) -> Option<&'static str> {
            connection_refusal(&record.row.connection).or_else(|| {
                record
                    .row
                    .job
                    .is_none()
                    .then_some("payload cannot be read")
            })
        }

        /// The framework has no public way to push a stored payload, so its own command does it, in
        /// this app's binary, directory and environment. Its text output is not for our reader; the
        /// caller looks at the rows afterwards.
        async fn requeue(&self, ids: &[String]) {
            use std::process::Stdio;
            let Ok(binary) = std::env::current_exe() else {
                return;
            };
            let _ = tokio::process::Command::new(binary)
                .arg("queue:retry")
                .args(ids)
                .arg("--no-interaction")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }

        async fn has_row(&self, row: i64) -> Result<bool, Unavailable> {
            self.query()?.filter(col("id").eq(row)).exists().await.map_err(unavailable)
        }
    }
}

/// Without the `database` feature there is no public way to see failed jobs.
#[cfg(not(feature = "database"))]
struct FailedTable;

#[cfg(not(feature = "database"))]
impl FailedTable {
    fn new() -> Self {
        Self
    }
}

#[cfg(not(feature = "database"))]
impl Store for FailedTable {
    fn unsupported(&self) -> Option<&'static str> {
        Some("store cannot be listed")
    }

    async fn scan(&self, _: &Filter, _: Option<i64>, _: bool, _: usize) -> Result<Vec<Row>, Unavailable> {
        Err(Unavailable)
    }

    async fn find(&self, _: &str) -> Result<Option<Record>, Unavailable> {
        Err(Unavailable)
    }

    async fn forget(&self, _: &str) -> Result<bool, Unavailable> {
        Err(Unavailable)
    }

    fn refusal(&self, _: &Record) -> Option<&'static str> {
        None
    }

    async fn requeue(&self, _: &[String]) {}

    async fn has_row(&self, _: i64) -> Result<bool, Unavailable> {
        Err(Unavailable)
    }
}

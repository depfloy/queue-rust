//! The only module that names Laravel Rust APIs.
//!
//! `laravel-rust` is pre-1.0 and may rename things in any minor release, so every framework type,
//! function, macro and event this crate uses is in this file. The rest of the crate (`protocol`,
//! `sender`, `watch`) is plain Rust. Tested against laravel-rust 0.2.0.
//!
//! Framework facts this module relies on (laravel-rust 0.2.0):
//! - `ServiceProvider::config` gets the app's `Env` (process environment plus `.env`), so the two
//!   variables below are read there, not from `std::env`.
//! - The queue worker dispatches `JobFailed` (permanent failure only, carries the error) and then
//!   `JobProcessed` (every attempt, carries outcome and duration) in the job's task, awaiting each
//!   listener. The error's type is kept from the first and attached to the second.
//! - `QueueManager::sizes` returns all-zero sizes for `sync`/`discard`, `None` for drivers that
//!   can't count, and estimates (`approximate`) on SQS.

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

/// Registers the `depfloy:queue-stats` command and the job listeners.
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
        app.commands().add::<QueueStats>();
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

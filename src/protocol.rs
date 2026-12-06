//! Depfloy Queues wire protocol v1, sections 1 (snapshot line) and 2 (job datagram).
//!
//! Framework-independent: nothing here names a `laravel` type, so a framework upgrade never
//! touches this file. Field names and limits follow `.context/queues-wire-protocol.md`.

use serde::Serialize;

/// Protocol version (`v`).
pub const PROTOCOL_VERSION: u8 = 1;
/// `runtime` value for this layer.
pub const RUNTIME: &str = "rust";
/// This crate's version, sent as `layer_version`.
pub const LAYER_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Largest datagram the manager accepts.
pub const MAX_DATAGRAM_BYTES: usize = 4096;
/// `job`, `queue` and `exception` are cut to this many characters.
pub const MAX_NAME_CHARS: usize = 255;
/// `connection` is cut to this many characters (revision 3 item 8: the platform refuses longer).
pub const MAX_CONNECTION_CHARS: usize = 64;
/// Snapshot `driver` is cut to this many characters.
pub const MAX_DRIVER_CHARS: usize = 32;
/// `layer_version` / `framework_version` are cut to this many characters.
pub const MAX_VERSION_CHARS: usize = 64;
/// Drivers that keep no countable queue: always `supported: false` (revision 3 item 7).
pub const UNCOUNTABLE_DRIVERS: [&str; 4] = ["sync", "null", "discard", "cloud"];

/// How a job attempt ended, in protocol terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Succeeded,
    Failed,
    Released,
    Discarded,
}

/// §1: one line printed by `depfloy:queue-stats`.
#[derive(Debug, Serialize)]
pub struct Snapshot<'a> {
    pub v: u8,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub ts: u64,
    pub runtime: &'static str,
    pub layer_version: &'static str,
    pub framework_version: &'a str,
    pub queues: Vec<SnapshotRow>,
}

impl<'a> Snapshot<'a> {
    #[must_use]
    pub fn new(framework_version: &'a str, queues: Vec<SnapshotRow>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: "snapshot",
            ts: unix_now(),
            runtime: RUNTIME,
            layer_version: truncate_chars(LAYER_VERSION, MAX_VERSION_CHARS),
            framework_version: truncate_chars(framework_version, MAX_VERSION_CHARS),
            queues,
        }
    }
}

/// §1: one queue in a snapshot. `supported: false` rows carry no counts.
#[derive(Debug, Serialize)]
pub struct SnapshotRow {
    pub connection: String,
    pub driver: String,
    pub queue: String,
    pub supported: bool,
    #[serde(flatten)]
    pub counts: Option<Counts>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Counts {
    pub pending: u64,
    pub delayed: u64,
    pub reserved: u64,
    /// Always present on supported rows; `null` when the queue is empty or the driver can't tell.
    pub oldest_pending_age_ms: Option<u64>,
    /// Only sent when `true` (SQS estimates).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub approximate: bool,
}

impl SnapshotRow {
    #[must_use]
    pub fn supported(connection: &str, driver: &str, queue: &str, counts: Counts) -> Self {
        Self {
            connection: truncate_chars(connection, MAX_CONNECTION_CHARS).to_owned(),
            driver: truncate_chars(driver, MAX_DRIVER_CHARS).to_owned(),
            queue: truncate_chars(queue, MAX_NAME_CHARS).to_owned(),
            supported: true,
            counts: Some(counts),
            reason: None,
        }
    }

    /// `reason` is a fixed category, never a driver error text (those can hold connection URLs).
    #[must_use]
    pub fn unsupported(connection: &str, driver: &str, queue: &str, reason: &'static str) -> Self {
        Self {
            connection: truncate_chars(connection, MAX_CONNECTION_CHARS).to_owned(),
            driver: truncate_chars(driver, MAX_DRIVER_CHARS).to_owned(),
            queue: truncate_chars(queue, MAX_NAME_CHARS).to_owned(),
            supported: false,
            counts: None,
            reason: Some(reason),
        }
    }
}

/// §2: one datagram per finished attempt. `wait_ms` and `memory_peak_bytes` are not available
/// in Laravel Rust and are omitted.
#[derive(Debug, Serialize)]
pub struct JobEvent {
    pub v: u8,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub ts: u64,
    pub runtime: &'static str,
    pub connection: String,
    pub queue: String,
    pub job: String,
    pub outcome: Outcome,
    pub duration_ms: u64,
    pub attempt: u32,
    pub exception: Option<String>,
    pub pid: u32,
}

impl JobEvent {
    /// Builds the event. `job` and `exception` are cut to [`MAX_NAME_CHARS`] characters.
    #[must_use]
    pub fn new(
        connection: &str,
        queue: &str,
        job: &str,
        outcome: Outcome,
        duration_ms: u64,
        attempt: u32,
        exception: Option<&str>,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: "job",
            ts: unix_now(),
            runtime: RUNTIME,
            connection: truncate_chars(connection, MAX_CONNECTION_CHARS).to_owned(),
            queue: truncate_chars(queue, MAX_NAME_CHARS).to_owned(),
            job: truncate_chars(job, MAX_NAME_CHARS).to_owned(),
            outcome,
            duration_ms,
            attempt,
            exception: exception.map(|name| truncate_chars(name, MAX_NAME_CHARS).to_owned()),
            pid: std::process::id(),
        }
    }

    /// Encodes the datagram, or `None` if it can't be kept within [`MAX_DATAGRAM_BYTES`].
    ///
    /// With every string field capped at 255 characters (at most 4 bytes each) the encoded event
    /// stays far below the limit; the check guards against JSON escaping of control characters.
    #[must_use]
    pub fn encode(&self) -> Option<Vec<u8>> {
        let bytes = serde_json::to_vec(self).ok()?;
        (bytes.len() <= MAX_DATAGRAM_BYTES).then_some(bytes)
    }
}

/// The first `max` characters of `value`, never splitting a UTF-8 character.
#[must_use]
pub fn truncate_chars(value: &str, max: usize) -> &str {
    match value.char_indices().nth(max) {
        Some((end, _)) => &value[..end],
        None => value,
    }
}

/// Current time as unix seconds.
#[must_use]
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

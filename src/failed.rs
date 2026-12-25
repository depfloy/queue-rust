//! `depfloy:queue-failed`: arguments, paging rules and the JSON line it prints
//! (`tests/e2e/schema/failed-v1.schema.json`).
//!
//! Framework-independent, like `protocol`: the store behind it is the [`Store`] trait, implemented
//! in `framework`.

use std::collections::HashMap;
use std::future::Future;

use serde::Serialize;

use crate::protocol::{MAX_CONNECTION_CHARS, MAX_NAME_CHARS, PROTOCOL_VERSION, truncate_chars};

const LIST_DEFAULT: usize = 50;
const LIST_MAX: usize = 200;
/// Most jobs one `retry --job` or `forget --job` handles.
const BULK_MAX: usize = 1000;
/// Rows a `--job` filter reads at a time.
const SCAN_ROWS: usize = 500;
const MESSAGE_BYTES: usize = 4096;
const PAYLOAD_BYTES: usize = 65536;

const NOT_FOUND: &str = "not found";
const INVALID_ARGUMENTS: &str = "invalid arguments";
/// List reason of an app that discards failed jobs.
pub const NOT_KEPT: &str = "not kept";
const STORE_UNAVAILABLE: &str = "store unavailable";

/// The store could not answer. Details never travel with it: they can hold hosts and paths.
#[derive(Debug)]
pub struct Unavailable;

/// What a list or a bulk action is limited to. Times are unix seconds, both included.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub job: Option<String>,
    pub queue: Option<String>,
    pub connection: Option<String>,
    pub since: Option<i64>,
    pub until: Option<i64>,
}

/// One stored failure without its payload and error text.
#[derive(Debug, Clone)]
pub struct Row {
    /// The table's own row number, which orders the list and tells two failures of one job apart.
    pub row: i64,
    /// The id `queue:retry` accepts.
    pub id: String,
    pub job: Option<String>,
    pub connection: String,
    pub queue: String,
    pub failed_at: i64,
}

#[derive(Debug, Clone)]
pub struct Record {
    pub row: Row,
    pub payload: String,
    pub error: String,
}

/// What the command needs from the framework.
pub trait Store: Sync {
    /// `None`: failed jobs can be listed. Otherwise the `reason` of an unsupported list.
    fn unsupported(&self) -> Option<&'static str>;
    /// Up to `limit` rows after the row `after`, in row order, newest first when `newest_first`.
    /// `filter.job` may match too much; the caller compares the name.
    fn scan(
        &self,
        filter: &Filter,
        after: Option<i64>,
        newest_first: bool,
        limit: usize,
    ) -> impl Future<Output = Result<Vec<Row>, Unavailable>> + Send;
    fn find(&self, id: &str) -> impl Future<Output = Result<Option<Record>, Unavailable>> + Send;
    fn forget(&self, id: &str) -> impl Future<Output = Result<bool, Unavailable>> + Send;
    /// Why this record must not be given to [`requeue`](Self::requeue), if it must not.
    fn refusal(&self, record: &Record) -> Option<&'static str>;
    /// Queue the jobs again and delete the records of those that were queued.
    fn requeue(&self, ids: &[String]) -> impl Future<Output = ()> + Send;
    fn has_row(&self, row: i64) -> impl Future<Output = Result<bool, Unavailable>> + Send;
}

#[derive(Debug, Serialize)]
struct Entry {
    id: String,
    job: Option<String>,
    connection: String,
    queue: String,
    /// Always `null`: Laravel Rust stores an error's text, not its type, and the text must not
    /// appear in a list.
    exception: Option<&'static str>,
    failed_at: i64,
}

#[derive(Debug, Serialize)]
struct Detail {
    #[serde(flatten)]
    entry: Entry,
    message: String,
    /// Always `null`: Laravel Rust stores none.
    trace: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    payload: Option<String>,
}

#[derive(Debug, Serialize)]
struct Refused {
    id: String,
    error: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Body {
    FailedJobs {
        supported: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<&'static str>,
        jobs: Vec<Entry>,
        next: Option<String>,
    },
    FailedJob {
        job: Box<Detail>,
    },
    Result {
        action: &'static str,
        done: usize,
        missing: Vec<String>,
        failed: Vec<Refused>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
    Error {
        error: &'static str,
    },
}

/// The one line the command prints.
#[derive(Debug, Serialize)]
pub struct Reply {
    v: u8,
    #[serde(flatten)]
    body: Body,
}

impl Reply {
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        u8::from(matches!(self.body, Body::Error { .. }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Retry,
    Forget,
}

/// Runs one command line.
pub async fn run<S: Store>(store: &S, arguments: &[String]) -> Reply {
    let body = match act(store, arguments).await {
        Ok(body) => body,
        Err(error) => Body::Error { error },
    };
    Reply {
        v: PROTOCOL_VERSION,
        body,
    }
}

async fn act<S: Store>(store: &S, arguments: &[String]) -> Result<Body, &'static str> {
    let Input {
        action,
        ids,
        mut options,
    } = parse(arguments).ok_or(INVALID_ARGUMENTS)?;
    let allowed: &[&str] = match action.as_str() {
        "list" => &["limit", "before", "job", "queue", "connection", "since", "until"],
        "show" => &["payload"],
        "retry" | "forget" => &["job"],
        _ => return Err(INVALID_ARGUMENTS),
    };
    if options.keys().any(|name| !allowed.contains(&name.as_str())) {
        return Err(INVALID_ARGUMENTS);
    }

    match (action.as_str(), ids.as_slice()) {
        ("list", []) => list(store, options).await,
        ("show", [id]) => show(store, id, options.contains_key("payload")).await,
        ("retry", _) => change(store, Change::Retry, ids, options.remove("job")).await,
        ("forget", _) => change(store, Change::Forget, ids, options.remove("job")).await,
        _ => Err(INVALID_ARGUMENTS),
    }
}

struct Input {
    action: String,
    ids: Vec<String>,
    options: HashMap<String, String>,
}

/// `--name=value`, `--name value` and the flag `--payload`, anywhere on the line. Done here and
/// not by clap, so that a mistake is answered with JSON too.
fn parse(arguments: &[String]) -> Option<Input> {
    let mut words: Vec<String> = Vec::new();
    let mut options = HashMap::new();
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let Some(option) = argument.strip_prefix("--") else {
            words.push(argument.clone());
            continue;
        };
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name, value.to_owned()),
            None if option == "payload" => (option, String::new()),
            None => {
                let value = arguments.next()?;
                if value.starts_with("--") {
                    return None;
                }
                (option, value.clone())
            }
        };
        options.insert(name.to_owned(), value);
    }
    if words.is_empty() || words.iter().any(String::is_empty) {
        return None;
    }
    let mut ids = words.split_off(1);
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));

    Some(Input {
        action: words.remove(0),
        ids,
        options,
    })
}

async fn list<S: Store>(store: &S, mut options: HashMap<String, String>) -> Result<Body, &'static str> {
    let mut number = |name: &str| match options.remove(name) {
        None => Ok(None),
        Some(value) if value.len() <= 12 && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            value.parse::<i64>().map(Some).map_err(|_| INVALID_ARGUMENTS)
        }
        Some(_) => Err(INVALID_ARGUMENTS),
    };
    let (limit, since, until) = (number("limit")?, number("since")?, number("until")?);
    let limit = match limit {
        None => LIST_DEFAULT,
        Some(limit) => usize::try_from(limit)
            .ok()
            .filter(|limit| (1..=LIST_MAX).contains(limit))
            .ok_or(INVALID_ARGUMENTS)?,
    };
    // An empty text option means "any", so a caller may pass all of them every time.
    let mut text = |name: &str| options.remove(name).filter(|value| !value.is_empty());
    let after = match text("before") {
        None => None,
        Some(cursor) => Some(decode_cursor(&cursor).ok_or(INVALID_ARGUMENTS)?),
    };
    let filter = Filter {
        job: text("job"),
        queue: text("queue"),
        connection: text("connection"),
        since,
        until,
    };

    if let Some(reason) = store.unsupported() {
        return Ok(unsupported(reason));
    }
    let Ok(mut rows) = scan(store, &filter, after, true, limit + 1).await else {
        return Ok(unsupported(STORE_UNAVAILABLE));
    };
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next = rows.last().filter(|_| more).map(|row| encode_cursor(row.row));

    Ok(Body::FailedJobs {
        supported: true,
        reason: None,
        jobs: rows.into_iter().map(entry).collect(),
        next,
    })
}

fn unsupported(reason: &'static str) -> Body {
    Body::FailedJobs {
        supported: false,
        reason: Some(reason),
        jobs: Vec::new(),
        next: None,
    }
}

async fn show<S: Store>(store: &S, id: &str, with_payload: bool) -> Result<Body, &'static str> {
    if store.unsupported() == Some(NOT_KEPT) {
        return Err(NOT_FOUND);
    }
    let record = store.find(id).await.map_err(|_| STORE_UNAVAILABLE)?.ok_or(NOT_FOUND)?;

    Ok(Body::FailedJob {
        job: Box::new(Detail {
            message: truncate_bytes(&record.error, MESSAGE_BYTES).to_owned(),
            trace: None,
            payload: with_payload.then(|| truncate_bytes(&record.payload, PAYLOAD_BYTES).to_owned()),
            entry: entry(record.row),
        }),
    })
}

/// Retries or forgets the given ids, or the jobs with exactly the name in `--job`.
async fn change<S: Store>(
    store: &S,
    change: Change,
    mut ids: Vec<String>,
    job: Option<String>,
) -> Result<Body, &'static str> {
    // Exactly one kind of target, and an empty --job is not "every job".
    if ids.is_empty() == job.is_none() || job.as_deref() == Some("") {
        return Err(INVALID_ARGUMENTS);
    }
    let mut more = false;
    let (mut done, mut missing, mut failed) = (0, Vec::new(), Vec::new());

    if store.unsupported() == Some(NOT_KEPT) {
        missing = ids;
        ids = Vec::new();
    } else if job.is_some() {
        let filter = Filter {
            job,
            ..Filter::default()
        };
        let mut rows = scan(store, &filter, None, false, BULK_MAX + 1)
            .await
            .map_err(|_| STORE_UNAVAILABLE)?;
        more = rows.len() > BULK_MAX;
        rows.truncate(BULK_MAX);
        ids = rows.into_iter().map(|row| row.id).collect();
    }

    let asked = ids.len();
    let mut unavailable = 0;
    let mut requeue: Vec<(i64, String)> = Vec::new();
    for id in ids {
        let outcome = match (store.find(&id).await, change) {
            (Err(Unavailable), _) => Err(STORE_UNAVAILABLE),
            (Ok(None), _) => Ok(false),
            (Ok(Some(record)), Change::Retry) => match store.refusal(&record) {
                Some(reason) => Err(reason),
                None => {
                    requeue.push((record.row.row, id));
                    continue;
                }
            },
            (Ok(Some(_)), Change::Forget) => store.forget(&id).await.map_err(|_| STORE_UNAVAILABLE),
        };
        match outcome {
            Ok(true) => done += 1,
            Ok(false) => missing.push(id),
            Err(error) => {
                unavailable += usize::from(error == STORE_UNAVAILABLE);
                failed.push(Refused { id, error });
            }
        }
    }
    if asked > 0 && unavailable == asked {
        return Err(STORE_UNAVAILABLE);
    }

    if !requeue.is_empty() {
        let ids: Vec<String> = requeue.iter().map(|(_, id)| id.clone()).collect();
        store.requeue(&ids).await;
        // The record is deleted only after the push, so the row tells what happened. By row and
        // not by id: a job that already failed again has a new row with the same id.
        for (row, id) in requeue {
            match store.has_row(row).await {
                Ok(false) => done += 1,
                Ok(true) => failed.push(Refused {
                    id,
                    error: "queue:retry did not queue it",
                }),
                Err(Unavailable) => failed.push(Refused {
                    id,
                    error: "result unknown: store unavailable",
                }),
            }
        }
    }

    Ok(Body::Result {
        action: match change {
            Change::Retry => "retry",
            Change::Forget => "forget",
        },
        done,
        missing,
        failed,
        more,
    })
}

/// Reads until `limit` rows have exactly the filter's job name.
async fn scan<S: Store>(
    store: &S,
    filter: &Filter,
    mut after: Option<i64>,
    newest_first: bool,
    limit: usize,
) -> Result<Vec<Row>, Unavailable> {
    let batch = if filter.job.is_some() { SCAN_ROWS } else { limit };
    let mut found = Vec::new();
    loop {
        let rows = store.scan(filter, after, newest_first, batch).await?;
        let last = rows.len() < batch;
        for row in rows {
            after = Some(row.row);
            let name = row.job.as_deref().map(|name| truncate_chars(name, MAX_NAME_CHARS));
            if filter.job.is_none() || filter.job.as_deref() == name {
                found.push(row);
                if found.len() == limit {
                    return Ok(found);
                }
            }
        }
        if last {
            return Ok(found);
        }
    }
}

fn entry(row: Row) -> Entry {
    Entry {
        id: row.id,
        job: row.job.map(|job| truncate_chars(&job, MAX_NAME_CHARS).to_owned()),
        connection: truncate_chars(&row.connection, MAX_CONNECTION_CHARS).to_owned(),
        queue: truncate_chars(&row.queue, MAX_NAME_CHARS).to_owned(),
        exception: None,
        failed_at: row.failed_at.max(0),
    }
}

/// The job name in a stored payload.
#[must_use]
pub fn payload_job(payload: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Named {
        job: String,
    }
    serde_json::from_str::<Named>(payload)
        .ok()
        .map(|payload| payload.job)
        .filter(|job| !job.is_empty())
}

/// The job name in the first part of a stored payload, `{"version":1,"id":"…","job":"…",`. `None`
/// when the part does not hold it, so the whole payload has to be read.
#[must_use]
pub fn payload_head_job(head: &str) -> Option<String> {
    let (before, after) = head.split_once("\"job\":")?;
    if before.len() > 80 || !before.starts_with("{\"version\":") {
        return None;
    }
    serde_json::Deserializer::from_str(after)
        .into_iter::<String>()
        .next()?
        .ok()
        .filter(|job| !job.is_empty())
}

fn encode_cursor(row: i64) -> String {
    format!("r{row:x}")
}

fn decode_cursor(cursor: &str) -> Option<i64> {
    i64::from_str_radix(cursor.strip_prefix('r')?, 16)
        .ok()
        .filter(|row| *row > 0)
}

/// At most `max` bytes of `value`, never splitting a character.
fn truncate_bytes(value: &str, max: usize) -> &str {
    if value.len() <= max {
        return value;
    }
    let end = (0..=max).rev().find(|end| value.is_char_boundary(*end)).unwrap_or(0);
    &value[..end]
}

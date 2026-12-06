//! E2E fixture: jobs with known outcomes and a command that dispatches them.
//!
//! Copied into the scaffolded test app as `src/e2e.rs` by `tests/e2e/inside.sh`. Not part of the
//! crate. Every job carries `SECRET-PAYLOAD-MARKER` in its payload and failing jobs put
//! `SECRET-ERROR-MARKER` in their error message, so the E2E can prove neither leaves the app.

use std::io::Write;

use laravel::console::command;
use laravel::prelude::*;
use laravel::queue::{Attempt, Queueable, job};

#[derive(Debug, thiserror::Error)]
#[error("boom: {0}")]
pub struct E2eBoom(String);

fn ran(tag: &str) {
    let path = std::env::var("E2E_RAN_LOG").unwrap_or_else(|_| "storage/e2e-ran.log".into());
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{tag}");
    }
}

#[derive(Queueable)]
pub struct E2eSucceeds {
    pub secret: String,
}

#[job]
impl E2eSucceeds {
    async fn handle(self) -> laravel::Result<()> {
        ran("succeeds");
        Ok(())
    }
}

/// Fails its first attempt, succeeds on the second.
#[derive(Queueable)]
pub struct E2eFlaky {
    pub secret: String,
}

#[job(tries = 2)]
impl E2eFlaky {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        if attempt.number() == 1 {
            return Err(E2eBoom(format!("SECRET-ERROR-MARKER {}", self.secret)).into());
        }
        ran("flaky");
        Ok(())
    }
}

/// Fails every attempt, so it fails for good on its second.
#[derive(Queueable)]
pub struct E2eAlwaysFails {
    pub secret: String,
}

#[job(tries = 2)]
impl E2eAlwaysFails {
    async fn handle(self) -> laravel::Result<()> {
        Err(E2eBoom(format!("SECRET-ERROR-MARKER {}", self.secret)).into())
    }
}

/// Releases itself on the first attempt, succeeds on the second.
#[derive(Queueable)]
pub struct E2eReleases {
    pub secret: String,
}

#[job(tries = 2)]
impl E2eReleases {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        if attempt.number() == 1 {
            attempt.release(0.seconds());
            return Ok(());
        }
        ran("releases");
        Ok(())
    }
}

/// Deletes itself.
#[derive(Queueable)]
pub struct E2eDeletes {
    pub secret: String,
}

#[job]
impl E2eDeletes {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        attempt.delete();
        Ok(())
    }
}

/// A job whose registered name is 300 characters, with multi-byte characters around the
/// 255-character cut.
#[derive(Queueable)]
pub struct E2eLongName {
    pub secret: String,
}

#[job(name = "e2e.long.aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaééééééééééééééééééééééééééééééééééééééééééééééééééé")]
impl E2eLongName {
    async fn handle(self) -> laravel::Result<()> {
        ran("long");
        Ok(())
    }
}

/// Dispatch E2E jobs.
#[command("e2e:dispatch")]
pub async fn dispatch_jobs(
    /// succeeds | flaky | fails | releases | deletes | long
    kind: String,
    #[arg(long, default_value_t = 1)] count: u32,
    #[arg(long)] connection: Option<String>,
    #[arg(long)] queue: Option<String>,
    /// Delay in seconds.
    #[arg(long, default_value_t = 0)]
    delay: i64,
) -> laravel::Result<()> {
    for _ in 0..count {
        let secret = "SECRET-PAYLOAD-MARKER".to_owned();
        macro_rules! send {
            ($job:expr) => {{
                let mut pending = $job.dispatch();
                if let Some(connection) = &connection {
                    pending = pending.on_connection(connection.clone());
                }
                if let Some(queue) = &queue {
                    pending = pending.on_queue(queue.clone());
                }
                if delay > 0 {
                    pending = pending.delay(delay.seconds());
                }
                pending.await?;
            }};
        }
        match kind.as_str() {
            "succeeds" => send!(E2eSucceeds { secret }),
            "flaky" => send!(E2eFlaky { secret }),
            "fails" => send!(E2eAlwaysFails { secret }),
            "releases" => send!(E2eReleases { secret }),
            "deletes" => send!(E2eDeletes { secret }),
            "long" => send!(E2eLongName { secret }),
            other => return Err(E2eBoom(format!("unknown kind {other}")).into()),
        }
    }
    Ok(())
}

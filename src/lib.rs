//! Depfloy Queues layer for Laravel Rust apps.
//!
//! Register the provider once in `src/app.rs`:
//!
//! ```ignore
//! laravel::Application::configure()
//!     .with_providers(|providers| {
//!         providers.add(depfloy_queue::DepfloyQueueServiceProvider);
//!     })
//! ```
//!
//! It adds the `depfloy:queue-stats` console command (queue sizes as JSON lines on stdout), the
//! `depfloy:queue-failed` command (list, show, retry and forget failed jobs, as JSON) and a
//! job listener that sends one datagram per finished job attempt to the unix socket named by
//! `DEPFLOY_QUEUE_SOCKET`. See README.md for what is sent.

#[cfg_attr(not(feature = "database"), allow(dead_code))]
mod failed;
mod framework;
mod protocol;
mod sender;
mod watch;

pub use framework::DepfloyQueueServiceProvider;

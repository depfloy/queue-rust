//! Which queues a snapshot covers (§1): the default connection's default queue, then
//! `DEPFLOY_QUEUE_WATCH`, then `--queues`, each a `conn:queue,conn:queue` list where a bare
//! `queue` means the default connection. Duplicates are dropped, order is kept.

/// One `connection:queue` pair to measure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub connection: String,
    pub queue: String,
}

/// Parses `conn:queue,queue,...`. Empty items are skipped; surrounding whitespace is trimmed.
#[must_use]
pub fn parse(list: &str, default_connection: &str) -> Vec<Target> {
    list.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .filter_map(|item| {
            let (connection, queue) = match item.split_once(':') {
                Some((connection, queue)) => (connection.trim(), queue.trim()),
                None => (default_connection, item),
            };
            let connection = if connection.is_empty() { default_connection } else { connection };
            (!queue.is_empty()).then(|| Target {
                connection: connection.to_owned(),
                queue: queue.to_owned(),
            })
        })
        .collect()
}

/// Merges target lists in order, dropping repeats.
#[must_use]
pub fn merge(lists: impl IntoIterator<Item = Vec<Target>>) -> Vec<Target> {
    let mut merged: Vec<Target> = Vec::new();
    for target in lists.into_iter().flatten() {
        if !merged.contains(&target) {
            merged.push(target);
        }
    }
    merged
}

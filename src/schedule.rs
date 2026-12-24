//! Runs actions side by side, each after those it depends on.
use crate::{Error, Result, fail, progress};
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// How an attempt at some work went.
pub enum Turn<T> {
    Done(T),
    /// Someone else is doing it.
    Claimed,
    /// There is no room for it now.
    Full,
}

/// How long to wait before looking again at what other processes are doing.
pub const AGAIN: Duration = Duration::from_millis(20);

/// What an action that has not run before is taken to need.
pub const SMALL: u64 = 200 << 20;
pub const LARGE: u64 = 1 << 30;

struct Queue {
    waiting: Vec<usize>,
    ready: BTreeSet<usize>,
    /// Those someone else has or that there is no room for, and when to try them again.
    later: VecDeque<(Instant, usize)>,
    running: usize,
    failures: Vec<(usize, Error)>,
}

/// Runs `f` for each node once all of its `deps` are done, trying again those that are not to be had yet. Returns the
/// failures in the order of their nodes; without `keep_going`, nothing starts after the first.
pub fn schedule(
    deps: &[Vec<usize>],
    jobs: usize,
    keep_going: bool,
    f: impl Fn(usize) -> Result<Turn<()>> + Sync,
) -> Vec<Error> {
    let mut users = vec![Vec::new(); deps.len()];
    for (node, deps) in deps.iter().enumerate() {
        deps.iter().for_each(|d| users[*d].push(node));
    }
    let waiting: Vec<usize> = deps.iter().map(|d| d.len()).collect();
    let ready = (0..deps.len()).filter(|n| waiting[*n] == 0).collect();
    let queue = Mutex::new(Queue { waiting, ready, later: VecDeque::new(), running: 0, failures: Vec::new() });
    let changed = Condvar::new();
    progress::begin(deps.len());
    // Whatever `f` was at stays as it is, and is only looked at if that is no error either.
    let f = |node| {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(node)));
        done.unwrap_or_else(|panic| {
            let text = panic.downcast_ref::<String>().map(String::as_str).or(panic.downcast_ref::<&str>().copied());
            fail!("this is a fault in Robin itself: {}", text.unwrap_or("it stopped at once"));
        })
    };
    let work = || {
        let mut q = queue.lock().unwrap();
        loop {
            let stop = !q.failures.is_empty() && !keep_going;
            if stop {
                q.ready.clear();
                q.later.clear();
            }
            while q.later.front().is_some_and(|(when, _)| *when <= Instant::now()) {
                let (_, node) = q.later.pop_front().expect("just seen");
                q.ready.insert(node);
            }
            let Some(node) = q.ready.pop_first() else {
                if q.running == 0 && q.later.is_empty() {
                    changed.notify_all();
                    return;
                }
                q = if q.later.is_empty() {
                    changed.wait(q).unwrap()
                } else {
                    changed.wait_timeout(q, AGAIN).unwrap().0
                };
                continue;
            };
            q.running += 1;
            drop(q);
            let result = f(node);
            q = queue.lock().unwrap();
            q.running -= 1;
            match result {
                Ok(Turn::Done(())) => {
                    progress::done_one();
                    for user in &users[node] {
                        q.waiting[*user] -= 1;
                        if q.waiting[*user] == 0 {
                            q.ready.insert(*user);
                        }
                    }
                    changed.notify_all();
                }
                Ok(Turn::Claimed) => q.later.push_back((Instant::now() + AGAIN, node)),
                Ok(Turn::Full) => {
                    q.later.push_back((Instant::now() + AGAIN, node));
                    // Other work would most likely find no room either.
                    q = changed.wait_timeout(q, AGAIN).unwrap().0;
                }
                Err(e) => {
                    q.failures.push((node, e));
                    changed.notify_all();
                }
            }
        }
    };
    std::thread::scope(|scope| {
        for _ in 0..jobs.min(deps.len()) {
            scope.spawn(work);
        }
    });
    let mut failures = queue.into_inner().unwrap().failures;
    failures.sort_by_key(|(node, _)| *node);
    failures.into_iter().map(|(_, e)| e).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_that_panics_is_a_failure() {
        let (tell, told) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let work = |node| if node == 0 { panic!("oh dear") } else { Ok(Turn::Done(())) };
            let _ = tell.send(schedule(&[vec![], vec![0], vec![]], 2, true, work));
        });
        let failures = told.recv_timeout(Duration::from_secs(10)).expect("it ends");
        assert_eq!(failures.len(), 1);
        assert!(failures[0].0.contains("oh dear"), "{}", failures[0]);
    }
}

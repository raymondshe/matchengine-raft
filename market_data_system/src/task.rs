//! Critical-task supervision.
//!
//! Every task whose disappearance would make the service lie about its health
//! registers here. A task that returns or panics drops its [`TaskGuard`], which
//! flips the task to `running: false`. `/health` becomes `503` and the binary
//! exits so Kubernetes restarts the pod. Normal shutdown calls
//! [`TaskHealth::begin_shutdown`] first, so a task ending during drain is not a
//! failure.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde::Serialize;
use tokio::sync::watch;

/// One critical task's last observed state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TaskStatus {
    pub running: bool,
    pub error: Option<String>,
    pub updated_ms: u64,
}

/// Shared liveness registry for the feed, history and HTTP tasks.
#[derive(Debug)]
pub struct TaskHealth {
    tasks: Mutex<BTreeMap<String, TaskStatus>>,
    failure: watch::Sender<bool>,
    shutting_down: AtomicBool,
}

impl Default for TaskHealth {
    fn default() -> Self {
        Self::new()
    }
}

impl TaskHealth {
    pub fn new() -> Self {
        let (failure, _) = watch::channel(false);
        Self {
            tasks: Mutex::new(BTreeMap::new()),
            failure,
            shutting_down: AtomicBool::new(false),
        }
    }

    /// Registers a critical task as running.
    pub fn register(&self, name: impl Into<String>) {
        self.tasks.lock().expect("task health lock").insert(
            name.into(),
            TaskStatus {
                running: true,
                error: None,
                updated_ms: now_ms(),
            },
        );
    }

    /// Registers `name` and returns a guard that marks it failed if the task
    /// ends before [`begin_shutdown`](Self::begin_shutdown).
    pub fn guard(self: &Arc<Self>, name: impl Into<String>) -> TaskGuard {
        let name = name.into();
        self.register(name.clone());
        TaskGuard {
            health: self.clone(),
            name,
            armed: true,
        }
    }

    /// Marks a task failed. The first reason wins; a guard dropping afterwards
    /// does not overwrite a more specific error.
    pub fn fail(&self, name: &str, reason: impl Into<String>) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let reason = reason.into();
        let log_reason = reason.clone();
        let notify = {
            let mut tasks = self.tasks.lock().expect("task health lock");
            match tasks.get_mut(name) {
                Some(status) if !status.running => false,
                Some(status) => {
                    status.running = false;
                    status.error = Some(reason);
                    status.updated_ms = now_ms();
                    true
                }
                None => {
                    tasks.insert(
                        name.to_string(),
                        TaskStatus {
                            running: false,
                            error: Some(reason),
                            updated_ms: now_ms(),
                        },
                    );
                    true
                }
            }
        };
        if notify {
            tracing::error!(task = name, error = %log_reason, "critical market-data task failed");
            let _ = self.failure.send(true);
        }
    }

    /// Ends the failure window before a controlled drain.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
    }

    /// Removes a controlled exit from the live task view. Failed tasks keep
    /// their error entry for `/ready`; a per-symbol retirement or drain must
    /// not leave a phantom running task behind as rotations accumulate.
    pub fn unregister(&self, name: &str) {
        self.tasks.lock().expect("task health lock").remove(name);
    }

    /// True when every registered task is running.
    pub fn healthy(&self) -> bool {
        self.tasks
            .lock()
            .expect("task health lock")
            .values()
            .all(|status| status.running)
    }

    pub fn snapshot(&self) -> BTreeMap<String, TaskStatus> {
        self.tasks.lock().expect("task health lock").clone()
    }

    /// Receives `true` on the first critical failure.
    pub fn failure_receiver(&self) -> watch::Receiver<bool> {
        self.failure.subscribe()
    }

    /// First concrete failure reason, for process exit logs.
    pub fn failure_reason(&self) -> String {
        let tasks = self.tasks.lock().expect("task health lock");
        let reasons: Vec<&str> = tasks
            .values()
            .filter_map(|status| status.error.as_deref())
            .collect();
        if reasons.is_empty() {
            "a critical task stopped".to_string()
        } else {
            reasons.join("; ")
        }
    }
}

/// Drop guard owned by one critical task.
#[derive(Debug)]
pub struct TaskGuard {
    health: Arc<TaskHealth>,
    name: String,
    armed: bool,
}

impl TaskGuard {
    /// Marks a controlled stop so dropping the guard is not a failure. A
    /// discovered symbol removed from the registry must stop its feed without
    /// failing the whole market-data process.
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if !self.armed {
            self.health.unregister(&self.name);
        } else if !self.health.shutting_down.load(Ordering::Acquire) {
            self.health.fail(&self.name, "task ended unexpectedly");
        }
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_guard_marks_the_task_failed() {
        let health = Arc::new(TaskHealth::new());
        assert!(health.healthy());
        {
            let _guard = health.guard("feed:eurusd");
            assert!(health.healthy());
        }
        let snapshot = health.snapshot();
        assert!(!snapshot["feed:eurusd"].running);
        assert_eq!(
            Some("task ended unexpectedly"),
            snapshot["feed:eurusd"].error.as_deref()
        );
        assert!(!health.healthy());
    }

    #[test]
    fn a_disarmed_guard_is_not_a_failure() {
        let health = Arc::new(TaskHealth::new());
        let mut guard = health.guard("discovered-feed");
        guard.disarm();
        drop(guard);
        assert!(health.healthy());
        assert!(!health.snapshot().contains_key("discovered-feed"));
    }

    #[test]
    fn an_armed_guard_still_fails() {
        let health = Arc::new(TaskHealth::new());
        let guard = health.guard("feed");
        drop(guard);
        assert!(!health.healthy());
        assert!(health.failure_reason().contains("task ended unexpectedly"));
    }

    #[test]
    fn shutdown_is_not_a_failure() {
        let health = Arc::new(TaskHealth::new());
        let guard = health.guard("feed:eurusd");
        health.begin_shutdown();
        drop(guard);
        assert!(health.healthy());
    }

    #[tokio::test]
    async fn a_panicking_task_is_supervised() {
        let health = Arc::new(TaskHealth::new());
        let task_health = health.clone();
        let handle = tokio::spawn(async move {
            let _guard = task_health.guard("feed:panics");
            panic!("injected feed panic");
        });
        assert!(handle.await.expect_err("task must panic").is_panic());
        assert!(!health.healthy());
        assert!(
            health
                .snapshot()
                .get("feed:panics")
                .and_then(|status| status.error.as_deref())
                .is_some()
        );
    }

    #[tokio::test]
    async fn the_failure_watch_fires_once() {
        let health = Arc::new(TaskHealth::new());
        let mut failure = health.failure_receiver();
        assert!(!*failure.borrow());
        health.fail("history-writer", "writer stopped");
        failure.changed().await.unwrap();
        assert!(*failure.borrow());
        assert_eq!("writer stopped", health.failure_reason());
    }
}

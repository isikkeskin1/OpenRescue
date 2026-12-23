//! Background work with real progress and cancellation.

use crate::{Fault, Result, Session, Sessions};
use rescue_core::Job;
use serde::Serialize;
use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Failed {
    pub name: String,
    pub reason: String,
}
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct ExportSummary {
    pub saved: u64,
    pub dest: String,
    pub failed: Vec<Failed>,
    /// Saved, but the content is damaged, incomplete or doubtful.
    pub problems: Vec<Failed>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Running,
    Done,
    Failed,
    Cancelled,
}
#[derive(Debug, Clone, Serialize)]
pub struct JobStatus {
    pub state: State,
    pub stage: String,
    pub done: u64,
    pub total: Option<u64>,
    /// Whether progress counts bytes or items.
    pub bytes: bool,
    pub error: Option<Fault>,
    pub session: Option<u64>,
    /// Things that did not work. Unlike warnings, never tucked away.
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
    pub export: Option<ExportSummary>,
}

/// What a finished job hands back.
#[derive(Default)]
pub struct Outcome {
    pub session: Option<Arc<dyn Session>>,
    pub problems: Vec<String>,
    pub warnings: Vec<String>,
    pub export: Option<ExportSummary>,
}

struct Stage {
    text: String,
    bytes: bool,
    job: Job,
    cancelled: bool,
}

/// Passed to a worker. Each stage has its own progress.
#[derive(Clone)]
pub struct Ctx(Arc<Mutex<Stage>>);

impl Default for Ctx {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(Stage {
            text: "Starting".into(),
            bytes: false,
            job: Job::new(),
            cancelled: false,
        })))
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Ctx {
    /// Starts a new stage and returns the job that measures it.
    pub fn stage(&self, text: &str, bytes: bool) -> Job {
        let mut s = lock(&self.0);
        s.text = text.into();
        s.bytes = bytes;
        s.job = Job::new();
        if s.cancelled {
            s.job.cancel();
        }
        s.job.clone()
    }
    pub fn cancel(&self) {
        let mut s = lock(&self.0);
        s.cancelled = true;
        s.job.cancel();
    }
    pub fn is_cancelled(&self) -> bool {
        lock(&self.0).cancelled
    }
}

struct Entry {
    ctx: Ctx,
    end: Option<JobStatus>,
}

#[derive(Clone, Default)]
pub struct Jobs(Arc<Mutex<(u64, HashMap<u64, Entry>)>>);

impl Jobs {
    pub fn start(
        &self,
        sessions: &Sessions,
        work: impl FnOnce(&Ctx) -> Result<Outcome> + Send + 'static,
    ) -> u64 {
        let ctx = Ctx::default();
        let id = {
            let mut inner = lock(&self.0);
            inner.0 += 1;
            let id = inner.0;
            inner.1.insert(
                id,
                Entry {
                    ctx: ctx.clone(),
                    end: None,
                },
            );
            id
        };
        let (jobs, sessions) = (self.clone(), sessions.clone());
        std::thread::spawn(move || {
            // A bug in one parser must not take the application down.
            let result = catch_unwind(AssertUnwindSafe(|| work(&ctx))).unwrap_or_else(|_| {
                Err(Fault::new(
                    "internal",
                    "OpenRescue hit an internal error. The source was not changed.",
                ))
            });
            let mut end = snapshot(&ctx);
            match result {
                Ok(out) => {
                    // Export can stop early and still report what it saved.
                    end.state = if ctx.is_cancelled() && out.export.is_some() {
                        State::Cancelled
                    } else {
                        State::Done
                    };
                    end.session = out.session.map(|s| sessions.add(s));
                    end.problems = out.problems;
                    end.warnings = out.warnings;
                    end.export = out.export;
                }
                Err(e) => {
                    end.state = if e.code == "cancelled" {
                        State::Cancelled
                    } else {
                        State::Failed
                    };
                    end.error = Some(e);
                }
            }
            if let Some(entry) = lock(&jobs.0).1.get_mut(&id) {
                entry.end = Some(end);
            }
        });
        id
    }

    /// A finished job is forgotten once its final status has been read.
    pub fn status(&self, id: u64) -> Result<JobStatus> {
        let mut inner = lock(&self.0);
        let entry = inner
            .1
            .get(&id)
            .ok_or_else(|| Fault::new("failed", "This task no longer exists."))?;
        if entry.end.is_none() {
            return Ok(snapshot(&entry.ctx));
        }
        Ok(inner.1.remove(&id).and_then(|e| e.end).expect("checked"))
    }

    /// Cancels everything and waits for it to end, so that nothing is left
    /// half done or behind when the program closes. Gives up after `limit`.
    pub fn shut_down(&self, limit: Duration) {
        let start = Instant::now();
        loop {
            let inner = lock(&self.0);
            let mut busy = false;
            for e in inner.1.values().filter(|e| e.end.is_none()) {
                e.ctx.cancel();
                busy = true;
            }
            drop(inner);
            if !busy || start.elapsed() > limit {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn cancel(&self, id: u64) {
        if let Some(e) = lock(&self.0).1.get(&id) {
            e.ctx.cancel();
        }
    }
}

fn snapshot(ctx: &Ctx) -> JobStatus {
    let s = lock(&ctx.0);
    let p = s.job.progress();
    JobStatus {
        state: State::Running,
        stage: s.text.clone(),
        done: p.done,
        total: p.total,
        bytes: s.bytes,
        error: None,
        session: None,
        problems: vec![],
        warnings: vec![],
        export: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finish(jobs: &Jobs, id: u64) -> JobStatus {
        for _ in 0..500 {
            let s = jobs.status(id).unwrap();
            if s.state != State::Running {
                return s;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("job did not finish");
    }

    #[test]
    fn cancellation_reaches_later_stages() {
        let (jobs, sessions) = (Jobs::default(), Sessions::default());
        let id = jobs.start(&sessions, |ctx| {
            while !ctx.is_cancelled() {
                std::thread::yield_now();
            }
            ctx.stage("Second", true).check()?;
            Ok(Outcome::default())
        });
        jobs.cancel(id);
        assert_eq!(finish(&jobs, id).state, State::Cancelled);
        assert!(jobs.status(id).is_err());
    }

    #[test]
    fn closing_stops_the_work_and_lets_go_of_the_results() {
        struct Empty;
        impl Session for Empty {
            fn items(&self) -> &[crate::Item] {
                &[]
            }
            fn preview(&self, _: usize) -> Result<crate::Preview> {
                unreachable!()
            }
            fn export(&self, _: &[usize], _: &std::path::Path, _: &Ctx) -> Result<ExportSummary> {
                unreachable!()
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        let (jobs, sessions) = (Jobs::default(), Sessions::default());
        let open: Arc<dyn Session> = Arc::new(Empty);
        sessions.add(open.clone());
        let held = open.clone();
        jobs.start(&sessions, move |ctx| {
            while !ctx.is_cancelled() {
                std::thread::yield_now();
            }
            Ok(Outcome {
                session: Some(held),
                ..Default::default()
            })
        });
        jobs.shut_down(Duration::from_secs(5));
        sessions.clear();
        assert_eq!(Arc::strong_count(&open), 1);
    }

    #[test]
    fn a_panic_becomes_a_failed_job() {
        let (jobs, sessions) = (Jobs::default(), Sessions::default());
        let id = jobs.start(&sessions, |_| panic!("deliberate"));
        let s = finish(&jobs, id);
        assert_eq!(
            (s.state, s.error.unwrap().code),
            (State::Failed, "internal")
        );
    }
}

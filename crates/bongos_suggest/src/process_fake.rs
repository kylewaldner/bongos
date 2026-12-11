//! A fake [`ProcessHost`] and a fake [`SessionTimer`] for tests: processes whose output the test
//! writes line by line, and sleeps that end only when the test fires them.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use futures::channel::{mpsc, oneshot};
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use serde_json::{Value, json};

use super::{ClaudeProcess, LaunchSpec, ProcessHost};
use crate::session::SessionTimer;

/// One process the fake host started.
#[derive(Clone)]
pub(crate) struct FakeProcess {
    pub spec: LaunchSpec,
    written: Rc<RefCell<Vec<String>>>,
    output: Rc<RefCell<Option<mpsc::UnboundedSender<String>>>>,
    alive: Rc<Cell<bool>>,
}

impl FakeProcess {
    /// The lines the session wrote, in order.
    pub fn written(&self) -> Vec<String> {
        self.written.borrow().clone()
    }

    /// The turn ids of the user turns written so far, in order.
    pub fn turn_ids(&self) -> Vec<String> {
        self.written()
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter_map(|event| event.get("uuid").and_then(Value::as_str).map(String::from))
            .collect()
    }

    /// The prompt of the last turn written.
    pub fn last_prompt(&self) -> Option<String> {
        let line = self.written().last()?.clone();
        let event: Value = serde_json::from_str(&line).ok()?;
        event
            .pointer("/message/content")
            .and_then(Value::as_str)
            .map(String::from)
    }

    /// Writes a line of output.
    pub fn emit(&self, line: impl Into<String>) {
        if let Some(output) = self.output.borrow().as_ref() {
            output.unbounded_send(line.into()).ok();
        }
    }

    /// Ends the turn `turn_id` with `text` and a running cost total of `total_cost_usd`.
    pub fn reply(&self, turn_id: &str, text: &str, total_cost_usd: f64) {
        self.emit(
            json!({
                "type": "result",
                "subtype": "success",
                "is_error": false,
                "result": text,
                "total_cost_usd": total_cost_usd,
                "user_message_uuid": turn_id,
            })
            .to_string(),
        );
    }

    /// Answers the last turn written with an empty proposal list.
    pub fn reply_last(&self, total_cost_usd: f64) {
        let id = self.turn_ids().last().cloned().expect("a turn was written");
        self.reply(&id, r#"{"proposals": []}"#, total_cost_usd);
    }

    /// Closes the output, as a process that died.
    pub fn die(&self) {
        self.output.borrow_mut().take();
    }

    /// Whether the session still holds the process (it is killed when dropped).
    pub fn alive(&self) -> bool {
        self.alive.get()
    }
}

#[derive(Default)]
struct HostState {
    processes: Vec<FakeProcess>,
    fail_spawn: bool,
}

/// A host whose processes the test drives.
#[derive(Clone, Default)]
pub(crate) struct FakeHost {
    state: Rc<RefCell<HostState>>,
}

impl FakeHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// The processes started so far.
    pub fn spawned(&self) -> usize {
        self.state.borrow().processes.len()
    }

    /// Process `index`, in start order.
    pub fn process(&self, index: usize) -> FakeProcess {
        self.state.borrow().processes[index].clone()
    }

    /// The last process started.
    pub fn last(&self) -> FakeProcess {
        self.state
            .borrow()
            .processes
            .last()
            .cloned()
            .expect("a process was started")
    }

    /// Makes every later start fail.
    pub fn fail_spawns(&self, fail: bool) {
        self.state.borrow_mut().fail_spawn = fail;
    }
}

impl ProcessHost for FakeHost {
    fn spawn(&self, spec: &LaunchSpec) -> Result<Box<dyn ClaudeProcess>> {
        if self.state.borrow().fail_spawn {
            return Err(anyhow!("fake start failure"));
        }
        let (output, lines) = mpsc::unbounded();
        let process = FakeProcess {
            spec: spec.clone(),
            written: Rc::default(),
            output: Rc::new(RefCell::new(Some(output))),
            alive: Rc::new(Cell::new(true)),
        };
        self.state.borrow_mut().processes.push(process.clone());
        Ok(Box::new(FakeIo {
            written: process.written,
            alive: process.alive,
            lines,
        }))
    }
}

struct FakeIo {
    written: Rc<RefCell<Vec<String>>>,
    alive: Rc<Cell<bool>>,
    lines: mpsc::UnboundedReceiver<String>,
}

impl Drop for FakeIo {
    fn drop(&mut self) {
        self.alive.set(false);
    }
}

impl ClaudeProcess for FakeIo {
    fn send_line(&mut self, line: String) -> LocalBoxFuture<'_, Result<()>> {
        self.written.borrow_mut().push(line);
        futures::future::ready(Ok(())).boxed_local()
    }

    fn next_line(&mut self) -> LocalBoxFuture<'_, Option<String>> {
        self.lines.next().boxed_local()
    }
}

/// A timer whose sleeps end only when the test fires them.
#[derive(Clone, Default)]
pub(crate) struct FakeTimer {
    sleeps: Rc<RefCell<Vec<(Duration, oneshot::Sender<()>)>>>,
}

impl FakeTimer {
    pub fn new() -> Self {
        Self::default()
    }

    /// The sleeps still being waited on, in the order they started.
    pub fn pending(&self) -> Vec<Duration> {
        let mut sleeps = self.sleeps.borrow_mut();
        sleeps.retain(|(_, done)| !done.is_canceled());
        sleeps.iter().map(|(duration, _)| *duration).collect()
    }

    /// Ends every pending sleep of `duration`; the number ended.
    pub fn fire(&self, duration: Duration) -> usize {
        let mut sleeps = self.sleeps.borrow_mut();
        let mut fired = 0;
        let mut kept = Vec::new();
        for (length, done) in sleeps.drain(..) {
            if length == duration && !done.is_canceled() {
                done.send(()).ok();
                fired += 1;
            } else if !done.is_canceled() {
                kept.push((length, done));
            }
        }
        *sleeps = kept;
        fired
    }
}

impl SessionTimer for FakeTimer {
    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()> {
        let (done, wait) = oneshot::channel();
        self.sleeps.borrow_mut().push((duration, done));
        async move {
            wait.await.ok();
        }
        .boxed_local()
    }
}

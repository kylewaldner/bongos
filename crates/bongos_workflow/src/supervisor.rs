//! What the two runners share when they supervise a child process: the table of tries in flight
//! ([`TryTable`]) over processes it can poll and stop ([`Supervised`]), and what an agent CLI
//! tells the runner ([`AgentCli`]).

use std::fs::File;
use std::io::BufRead;
use std::path::Path;
use std::time::Instant;

use bongos_unattended_model::usage;
use bongos_workflow_model::NodeKey;
use serde_json::Value;

use crate::process::NodeProcess;
use crate::runner_claude::Outcome;

/// One try of a node in a run: the run's id and the node's key. The runtime names the tries it
/// stops with [`crate::runtime::Runner::stop`] this way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TryRef {
    /// The id of the run the try belongs to.
    pub run: String,
    /// The node key the try runs.
    pub key: NodeKey,
}

/// How the process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The process exited with this code.
    Code(i32),
    /// Killed by a signal (the output cap stops it this way), or its status could not be read.
    Abnormal,
    /// The runner's timer stopped it.
    TimedOut,
}

/// The exit status and the last non-empty stderr line, for a failure message.
pub fn exit_detail(exit: Exit, stderr: &str) -> String {
    let status = match exit {
        Exit::Code(code) => format!("exit code {code}"),
        Exit::Abnormal | Exit::TimedOut => "killed".to_string(),
    };
    match stderr.lines().rev().find(|line| !line.trim().is_empty()) {
        Some(line) => format!("{status}: {}", line.trim()),
        None => status,
    }
}

/// A process a runner supervises: [`NodeProcess`], or a fake in tests.
pub trait Supervised: Sized {
    /// Whether the process has exited (and was reaped).
    fn has_exited(&mut self) -> bool;
    /// How an exited process ended; a status that cannot be read is [`Exit::Abnormal`].
    fn exit(&mut self) -> Exit;
    /// The process id, which is also its process group.
    fn pid(&self) -> u32;
    /// Whether the process group still has a live member.
    fn group_alive(&self) -> bool;
    /// Stops every process together, with one shared grace period.
    fn stop_all(processes: &mut [Self]);
}

/// What a [`TryTable`] needs to know of an entry: the try it is.
pub trait TryEntry {
    fn run(&self) -> &str;
    fn key(&self) -> &NodeKey;
}

/// The tries a runner has in flight, each with its process, in start order.
pub struct TryTable<T, P: Supervised = NodeProcess> {
    tries: Vec<(T, P)>,
}

impl<T, P: Supervised> Default for TryTable<T, P> {
    fn default() -> Self {
        Self { tries: Vec::new() }
    }
}

impl<T, P: Supervised> TryTable<T, P> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a started try.
    pub fn push(&mut self, entry: T, process: P) {
        self.tries.push((entry, process));
    }

    /// Takes out the tries whose process exited or that `must_stop` says to stop at `now`, and
    /// maps each to its result with `ended`, in table order. A try that must stop ends
    /// [`Exit::TimedOut`] unless its process had exited. One shared stop covers the timed-out
    /// tries and the exited ones whose group still has a live member (background children must
    /// not outlive the node); a group with no live member is left alone, since its id may be
    /// reused. `ended` runs after that stop.
    pub fn poll<R>(
        &mut self,
        now: Instant,
        mut ended: impl FnMut(T, Exit) -> R,
        must_stop: impl Fn(&T, Instant) -> bool,
    ) -> Vec<R> {
        self.poll_with(
            now,
            |entry, _, exit| ended(entry, exit),
            must_stop,
            |process, exit| exit == Exit::TimedOut || process.group_alive(),
        )
    }

    /// [`TryTable::poll`] with the stop rule given: `needs_stop` says which taken tries the
    /// shared stop covers, from each one's process and exit. `ended` also gets the process, once
    /// the stop is done.
    pub fn poll_with<R>(
        &mut self,
        now: Instant,
        mut ended: impl FnMut(T, P, Exit) -> R,
        must_stop: impl Fn(&T, Instant) -> bool,
        needs_stop: impl Fn(&P, Exit) -> bool,
    ) -> Vec<R> {
        let mut taken: Vec<(T, P, Exit)> = Vec::new();
        let mut index = 0;
        while index < self.tries.len() {
            let (entry, process) = &mut self.tries[index];
            let stop = must_stop(entry, now);
            if !process.has_exited() && !stop {
                index += 1;
                continue;
            }
            let (entry, mut process) = self.tries.remove(index);
            let exit = if process.has_exited() {
                process.exit()
            } else {
                Exit::TimedOut
            };
            taken.push((entry, process, exit));
        }
        let mut stopping: Vec<P> = Vec::new();
        // A `None` process is the next one of `stopping`, in order.
        let mut done: Vec<(T, Option<P>, Exit)> = Vec::new();
        for (entry, process, exit) in taken {
            if needs_stop(&process, exit) {
                stopping.push(process);
                done.push((entry, None, exit));
            } else {
                done.push((entry, Some(process), exit));
            }
        }
        if !stopping.is_empty() {
            P::stop_all(&mut stopping);
        }
        let mut stopped = stopping.into_iter();
        done.into_iter()
            .filter_map(|(entry, process, exit)| {
                let process = process.or_else(|| stopped.next())?;
                Some(ended(entry, process, exit))
            })
            .collect()
    }

    /// The processes in flight, in table order.
    pub fn processes_mut(&mut self) -> impl Iterator<Item = &mut P> {
        self.tries.iter_mut().map(|(_, process)| process)
    }
}

impl<T: TryEntry, P: Supervised> TryTable<T, P> {
    /// Removes the tries `tries` names and stops their processes together (one shared grace
    /// period); they are never polled again. Returns their entries in table order, once their
    /// processes are stopped.
    pub fn stop(&mut self, tries: &[TryRef]) -> Vec<T> {
        let (stopped, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.tries)
            .into_iter()
            .partition(|(entry, _)| {
                tries
                    .iter()
                    .any(|t| t.run == entry.run() && t.key == *entry.key())
            });
        self.tries = kept;
        let (entries, mut processes): (Vec<T>, Vec<P>) = stopped.into_iter().unzip();
        if !processes.is_empty() {
            P::stop_all(&mut processes);
        }
        entries
    }

    /// The tries in flight, in table order.
    pub fn in_flight(&self) -> Vec<TryRef> {
        self.tries
            .iter()
            .map(|(entry, _)| TryRef {
                run: entry.run().to_string(),
                key: entry.key().clone(),
            })
            .collect()
    }
}

/// What a runner asks of an agent CLI: the arguments of a try, how a finished try ended, how its
/// stream file is read, and the words that say nobody is logged in.
pub trait AgentCli {
    /// Everything one try needs.
    type Node;
    /// The arguments of one try, after the program.
    fn args(&self, node: &Self::Node, system_file: &Path) -> Vec<String>;
    /// How a finished try of `key` ended, from its stream (as [`AgentCli::scan_stream`] read it),
    /// the end of its stderr and its exit.
    fn classify(
        &self,
        key: &NodeKey,
        node: &Self::Node,
        stream: &str,
        stderr: &str,
        exit: Exit,
    ) -> Outcome;
    /// The part of a stream file [`AgentCli::classify`] looks at.
    fn scan_stream(&self, path: &Path) -> String;
    /// Lowercase words whose presence in output says the CLI is logged out.
    fn logged_out_words(&self) -> &'static [&'static str];
}

/// What Claude Code says when nobody is logged in, lowercase.
pub(crate) const LOGGED_OUT_WORDS: &[&str] =
    &["not logged in", "invalid api key", "please run /login"];

pub(crate) fn says_logged_out(text: &str) -> bool {
    let text = text.to_lowercase();
    LOGGED_OUT_WORDS.iter().any(|words| text.contains(words))
}

/// Reads a stream file line by line and keeps only what
/// [`classify`](crate::runner_claude::classify) looks at: the first init event, the last rate
/// limit event and the last one that was not allowed, and the last result event, so a long
/// stream is never held in memory.
pub(crate) fn read_stream(path: &Path) -> String {
    let Ok(file) = File::open(path) else {
        return String::new();
    };
    let mut reader = std::io::BufReader::new(file);
    let (mut init, mut result): (Option<String>, Option<String>) = (None, None);
    let (mut limit, mut refused): (Option<String>, Option<String>) = (None, None);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buffer);
        let line = line.trim_end();
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match event.get("type").and_then(Value::as_str) {
            Some("result") => result = Some(line.to_string()),
            Some("rate_limit_event") => {
                let allowed = event
                    .get("rate_limit_info")
                    .and_then(|info| info.get("status"))
                    .and_then(Value::as_str)
                    .is_some_and(|status| usage::ALLOWED_STATUSES.contains(&status));
                if !allowed {
                    refused = Some(line.to_string());
                }
                limit = Some(line.to_string());
            }
            Some("system")
                if init.is_none()
                    && event.get("subtype").and_then(Value::as_str) == Some("init") =>
            {
                init = Some(line.to_string());
            }
            _ => {}
        }
    }
    let limits = match (refused, limit) {
        (Some(refused), Some(limit)) if refused != limit => vec![refused, limit],
        (refused, limit) => limit.or(refused).into_iter().collect(),
    };
    init.into_iter()
        .chain(limits)
        .chain(result)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
#[path = "supervisor_tests.rs"]
mod tests;

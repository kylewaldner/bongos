//! The try table over fake processes: no process starts, and no test reads the clock for a
//! decision (the stop rule is a flag on the entry).

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use bongos_workflow_model::NodeKey;

use super::{Exit, Supervised, TryEntry, TryRef, TryTable};

/// What a fake process shows and what was done to it, shared with the test.
#[derive(Default)]
struct World {
    /// Each `stop_all` call, with the pids it stopped.
    stops: Vec<Vec<u32>>,
    /// The pids whose process has exited, with their status (`None` cannot be read).
    exited: Vec<(u32, Option<i32>)>,
    /// The pids whose group still has a live member.
    live_groups: Vec<u32>,
    /// The pids asked whether they exited.
    asked: Vec<u32>,
}

struct Fake {
    pid: u32,
    world: Rc<RefCell<World>>,
}

impl Supervised for Fake {
    fn has_exited(&mut self) -> bool {
        let mut world = self.world.borrow_mut();
        world.asked.push(self.pid);
        world.exited.iter().any(|(pid, _)| *pid == self.pid)
    }

    fn exit(&mut self) -> Exit {
        let world = self.world.borrow();
        match world.exited.iter().find(|(pid, _)| *pid == self.pid) {
            Some((_, Some(code))) => Exit::Code(*code),
            _ => Exit::Abnormal,
        }
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn group_alive(&self) -> bool {
        self.world.borrow().live_groups.contains(&self.pid)
    }

    fn stop_all(processes: &mut [Self]) {
        let Some(first) = processes.first() else {
            return;
        };
        let pids = processes.iter().map(|process| process.pid()).collect();
        first.world.borrow_mut().stops.push(pids);
    }
}

#[derive(Debug, PartialEq)]
struct Entry {
    run: String,
    key: NodeKey,
    /// Whether the stop rule says this try must stop.
    overdue: bool,
}

impl TryEntry for Entry {
    fn run(&self) -> &str {
        &self.run
    }

    fn key(&self) -> &NodeKey {
        &self.key
    }
}

fn entry(node: &str) -> Entry {
    Entry {
        run: "run-1".to_string(),
        key: NodeKey::new(node, 1),
        overdue: false,
    }
}

fn table(nodes: &[&str]) -> (TryTable<Entry, Fake>, Rc<RefCell<World>>) {
    let world = Rc::new(RefCell::new(World::default()));
    let mut table = TryTable::new();
    for (index, node) in nodes.iter().enumerate() {
        let pid = 100 + index as u32;
        table.push(
            entry(node),
            Fake {
                pid,
                world: world.clone(),
            },
        );
    }
    (table, world)
}

fn poll(table: &mut TryTable<Entry, Fake>) -> Vec<(String, Exit)> {
    table.poll(
        Instant::now(),
        |entry, exit| (entry.key.node, exit),
        |entry, _| entry.overdue,
    )
}

fn try_ref(node: &str) -> TryRef {
    TryRef {
        run: "run-1".to_string(),
        key: NodeKey::new(node, 1),
    }
}

#[test]
fn exited_tries_end_with_their_code_or_abnormal_and_the_rest_stay() {
    let (mut table, world) = table(&["a", "b", "c"]);
    world.borrow_mut().exited = vec![(100, Some(3)), (102, None)];
    assert_eq!(
        poll(&mut table),
        vec![
            ("a".to_string(), Exit::Code(3)),
            ("c".to_string(), Exit::Abnormal)
        ]
    );
    assert!(world.borrow().stops.is_empty(), "no group was alive");
    assert_eq!(table.in_flight(), vec![try_ref("b")]);
}

#[test]
fn a_try_that_must_stop_times_out_and_is_stopped() {
    let world = Rc::new(RefCell::new(World::default()));
    let mut table = TryTable::new();
    table.push(
        Entry {
            overdue: true,
            ..entry("slow")
        },
        Fake {
            pid: 7,
            world: world.clone(),
        },
    );
    table.push(
        entry("quick"),
        Fake {
            pid: 8,
            world: world.clone(),
        },
    );
    assert_eq!(poll(&mut table), vec![("slow".to_string(), Exit::TimedOut)]);
    assert_eq!(world.borrow().stops, vec![vec![7]]);
    assert_eq!(table.in_flight(), vec![try_ref("quick")]);
}

#[test]
fn an_exited_try_whose_group_lives_is_stopped_with_the_timed_out_ones() {
    let (mut table, world) = table(&["left-children", "clean", "slow"]);
    {
        let mut world = world.borrow_mut();
        world.exited = vec![(100, Some(0)), (101, Some(0))];
        world.live_groups = vec![100];
    }
    let ended = table.poll(
        Instant::now(),
        |entry, exit| (entry.key.node, exit),
        |entry, _| entry.key.node == "slow",
    );
    assert_eq!(
        ended,
        vec![
            ("left-children".to_string(), Exit::Code(0)),
            ("clean".to_string(), Exit::Code(0)),
            ("slow".to_string(), Exit::TimedOut),
        ]
    );
    assert_eq!(
        world.borrow().stops,
        vec![vec![100, 102]],
        "one shared stop"
    );
}

#[test]
fn stopping_two_stops_them_together_and_they_are_never_polled_again() {
    let (mut table, world) = table(&["a", "b", "c"]);
    let stopped = table.stop(&[try_ref("c"), try_ref("a")]);
    assert_eq!(stopped, vec![entry("a"), entry("c")]);
    assert_eq!(world.borrow().stops, vec![vec![100, 102]]);
    assert_eq!(table.in_flight(), vec![try_ref("b")]);

    world.borrow_mut().exited = vec![(100, Some(0)), (102, Some(0))];
    world.borrow_mut().asked.clear();
    assert!(poll(&mut table).is_empty());
    assert_eq!(world.borrow().asked, vec![101]);
}

#[test]
fn in_flight_lists_tries_in_start_order() {
    let (mut table, _world) = table(&["b", "a", "c"]);
    assert_eq!(
        table.in_flight(),
        vec![try_ref("b"), try_ref("a"), try_ref("c")]
    );
    assert!(table.stop(&[try_ref("missing")]).is_empty());
    assert_eq!(table.in_flight().len(), 3);
}

#[test]
fn an_empty_table_polls_nothing() {
    let (mut table, world) = table(&[]);
    let ended: Vec<()> = table.poll(
        Instant::now(),
        |_, _| panic!("nothing ended"),
        |_, _| panic!("nothing to judge"),
    );
    assert!(ended.is_empty());
    assert!(world.borrow().stops.is_empty());
    assert!(table.in_flight().is_empty());
}

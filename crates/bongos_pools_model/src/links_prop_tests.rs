//! Property test of the link check over generated trees of tasks with groups, with a seeded
//! SplitMix64 so every run checks the same cases: `check_links` accepts exactly the link sets
//! that leave no cycle through the item, by a brute-force closure over an explicit edge list.

use crate::links::check_links;
use crate::links_tests::{FakeFacts, item, item_link, task_link};
use crate::queue::{Item, ItemState, Link, LinkKind};

const SEEDS: u64 = 3000;

/// SplitMix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn task_id(index: usize) -> String {
    format!("t{index}")
}

/// The generated world: tasks `t0..`, with `parents[i] < i`; other items with seqs `1..`; the
/// item under check has seq `PROPOSED`.
struct World {
    parents: Vec<Option<usize>>,
    waits: Vec<Vec<usize>>,
    others: Vec<Item>,
    proposed: Item,
}

const PROPOSED: u64 = 9;
const GONE: &str = "gone";

fn random_links(rng: &mut Rng, tasks: usize, item_seqs: &[u64], own: u64) -> Vec<Link> {
    let mut links: Vec<Link> = Vec::new();
    for _ in 0..rng.below(3) {
        let link = match rng.below(5) {
            0 if !item_seqs.is_empty() => {
                item_link(item_seqs[rng.below(item_seqs.len() as u64) as usize])
            }
            1 => task_link(GONE),
            _ => task_link(&task_id(rng.below(tasks as u64) as usize)),
        };
        if link.kind == LinkKind::Item && link.id == format!("id-{own}") {
            continue;
        }
        if !links.iter().any(|other| other.id == link.id) {
            links.push(link);
        }
    }
    links
}

fn generate(seed: u64) -> World {
    let mut rng = Rng(seed);
    let tasks = 1 + rng.below(7) as usize;
    let parents: Vec<Option<usize>> = (0..tasks)
        .map(|index| {
            if index == 0 || rng.below(3) == 0 {
                None
            } else {
                Some(rng.below(index as u64) as usize)
            }
        })
        .collect();
    let waits: Vec<Vec<usize>> = (0..tasks)
        .map(|index| {
            if rng.below(4) == 0 {
                let target = rng.below(tasks as u64) as usize;
                if target != index {
                    return vec![target];
                }
            }
            Vec::new()
        })
        .collect();

    let states = [
        ItemState::Open,
        ItemState::Claimed,
        ItemState::Exhausted,
        ItemState::Done,
        ItemState::Closed,
    ];
    let count = rng.below(4);
    let mut seqs: Vec<u64> = (1..=count).collect();
    seqs.push(PROPOSED);
    let mut others = Vec::new();
    for seq in 1..=count {
        let mut other = item(seq, states[rng.below(states.len() as u64) as usize]);
        let before = random_links(&mut rng, tasks, &seqs, seq);
        let after: Vec<Link> = random_links(&mut rng, tasks, &seqs, seq)
            .into_iter()
            .filter(|link| !before.iter().any(|other| other.id == link.id))
            .collect();
        other.before = before;
        other.after = after;
        others.push(other);
    }
    seqs.pop();
    let mut proposed = item(PROPOSED, ItemState::Open);
    proposed.before = random_links(&mut rng, tasks, &seqs, PROPOSED);
    proposed.after = random_links(&mut rng, tasks, &seqs, PROPOSED);
    World {
        parents,
        waits,
        others,
        proposed,
    }
}

fn facts(world: &World) -> FakeFacts {
    let mut facts = FakeFacts::default();
    for (index, parent) in world.parents.iter().enumerate() {
        let parent = parent.map(task_id);
        let task = facts.add(&task_id(index), &format!("Task {index}"), parent.as_deref());
        task.waits = world.waits[index].iter().map(|&at| task_id(at)).collect();
    }
    facts
}

/// Whether `task` is `group` or lies under it, from the generated parents alone.
fn under(parents: &[Option<usize>], task: usize, group: usize) -> bool {
    let mut at = Some(task);
    while let Some(index) = at {
        if index == group {
            return true;
        }
        at = parents[index];
    }
    false
}

/// Whether the item under check lies on a cycle, by Floyd-Warshall over every edge.
fn oracle_cycle(world: &World) -> bool {
    let tasks = world.parents.len();
    let is_leaf = |index: usize| !world.parents.contains(&Some(index));
    let leaves = |group: usize| -> Vec<usize> {
        (0..tasks)
            .filter(|&index| is_leaf(index) && under(&world.parents, index, group))
            .collect()
    };
    let mut live: Vec<&Item> = vec![&world.proposed];
    live.extend(world.others.iter().filter(|other| {
        matches!(
            other.state,
            ItemState::Open | ItemState::Claimed | ItemState::Exhausted
        )
    }));
    let size = tasks + live.len();
    let task_of = |link: &Link| -> Option<usize> {
        (0..tasks).find(|&index| link.kind == LinkKind::Task && task_id(index) == link.id)
    };
    let item_of = |link: &Link| -> Option<usize> {
        live.iter()
            .position(|live| link.kind == LinkKind::Item && live.id == link.id)
            .map(|at| tasks + at)
    };

    let mut reach = vec![vec![false; size]; size];
    for (at, fix) in live.iter().enumerate() {
        let node = tasks + at;
        for link in &fix.after {
            if let Some(from) = task_of(link).or_else(|| item_of(link)) {
                reach[from][node] = true;
            }
        }
        for link in &fix.before {
            if let Some(task) = task_of(link) {
                reach[node][task] = true;
                for leaf in leaves(task) {
                    reach[node][leaf] = true;
                }
            } else if let Some(to) = item_of(link) {
                reach[node][to] = true;
            }
        }
    }
    for task in 0..tasks {
        let mut at = Some(task);
        while let Some(index) = at {
            for &waited in &world.waits[index] {
                if waited != task {
                    reach[waited][task] = true;
                }
            }
            at = world.parents[index];
        }
        for leaf in leaves(task) {
            if leaf != task {
                reach[leaf][task] = true;
            }
        }
    }
    for via in 0..size {
        for from in 0..size {
            if reach[from][via] {
                for to in 0..size {
                    if reach[via][to] {
                        reach[from][to] = true;
                    }
                }
            }
        }
    }
    reach[tasks][tasks]
}

#[test]
fn check_links_refuses_exactly_the_cycles() {
    let (mut accepted, mut refused, mut both_lists) = (0, 0, 0);
    for seed in 0..SEEDS {
        let world = generate(seed);
        let facts = facts(&world);
        let result = check_links(&world.proposed, &world.others, &facts);
        let in_both = world.proposed.before.iter().any(|link| {
            world
                .proposed
                .after
                .iter()
                .any(|other| other.kind == link.kind && other.id == link.id)
        });
        if in_both {
            let error = result.expect_err("a target in both lists is refused");
            assert!(
                error.contains("both before and after"),
                "seed {seed}: {error}"
            );
            both_lists += 1;
            continue;
        }
        let cycle = oracle_cycle(&world);
        match &result {
            Ok(_) => accepted += 1,
            Err(error) => {
                assert!(error.contains("fixes#9"), "seed {seed}: {error}");
                refused += 1;
            }
        }
        assert_eq!(
            result.is_err(),
            cycle,
            "seed {seed}: check_links gave {result:?}, the oracle found a cycle: {cycle}"
        );
        assert_eq!(
            result,
            check_links(&world.proposed, &world.others, &facts),
            "seed {seed}: not deterministic"
        );
    }
    assert!(accepted > 300, "only {accepted} accepted");
    assert!(refused > 100, "only {refused} refused");
    assert!(both_lists > 0);
}

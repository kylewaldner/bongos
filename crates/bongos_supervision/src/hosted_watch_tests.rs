//! The declarations the hosted dispatcher pass's watchers judge with: the shipped ones with the
//! project's laid over them, as the watcher host reads them.

use std::collections::BTreeMap;

use bongos_supervision_model::watchers::Builtin;

use crate::watcher_declarations;

fn builtins(files: &BTreeMap<String, String>) -> Vec<Builtin> {
    let mut builtins: Vec<Builtin> = watcher_declarations(files)
        .iter()
        .filter_map(|declaration| declaration.builtin())
        .collect();
    builtins.sort_by_key(|builtin| format!("{builtin:?}"));
    builtins
}

#[test]
fn the_hosted_watchers_use_the_shipped_declarations_under_the_projects() {
    let shipped = builtins(&BTreeMap::new());
    assert!(shipped.contains(&Builtin::Stall), "{shipped:?}");
    assert!(shipped.contains(&Builtin::Overrun), "{shipped:?}");

    // A project declaration turns the shipped stall watcher off.
    let off = BTreeMap::from([(
        "watchers/stall.toml".to_string(),
        "use = \"stall\"\nenabled = false\n".to_string(),
    )]);
    let laid = builtins(&off);
    assert!(!laid.contains(&Builtin::Stall), "{laid:?}");
    assert!(laid.contains(&Builtin::Overrun));

    // One that does not check leaves the shipped one in force.
    let broken = BTreeMap::from([(
        "watchers/stall.toml".to_string(),
        "use = \"stall\"\nfrobnicate = 1\n".to_string(),
    )]);
    assert!(builtins(&broken).contains(&Builtin::Stall));
}

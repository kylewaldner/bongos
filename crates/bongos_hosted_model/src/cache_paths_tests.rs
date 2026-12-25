use crate::cache_paths::*;

fn roots() -> Roots {
    Roots {
        home: "/home/runner".to_string(),
        workspace: Some("/home/work".to_string()),
        ..Roots::default()
    }
}

#[test]
fn confine_expands_home_and_tilde_and_keeps_roots() {
    let roots = roots();
    assert_eq!(
        confine("{home}/.cargo/registry", &roots).unwrap(),
        "/home/runner/.cargo/registry"
    );
    assert_eq!(confine("~/.npm", &roots).unwrap(), "/home/runner/.npm");
    assert_eq!(confine("~", &roots).unwrap(), "/home/runner");
    assert_eq!(
        confine("/home/work//a/./b", &roots).unwrap(),
        "/home/work/a/b"
    );
}

#[test]
fn confine_leaves_a_relative_path_relative() {
    assert_eq!(confine("./target/debug", &roots()).unwrap(), "target/debug");
}

#[test]
fn confine_refuses_each_bad_path_for_its_own_reason() {
    let roots = roots();
    assert_eq!(confine("  ", &roots), Err(Refusal::Empty));
    assert_eq!(confine("a/../b", &roots), Err(Refusal::ParentComponent));
    assert_eq!(
        confine("{home}/../x", &roots),
        Err(Refusal::ParentComponent)
    );
    assert_eq!(
        confine("/etc/passwd", &roots),
        Err(Refusal::OutsideRoots { roots: vec![] })
    );
    // A sibling that only shares a prefix of the name is not under the root.
    assert_eq!(
        confine("/home/runner2/x", &roots),
        Err(Refusal::OutsideRoots { roots: vec![] })
    );
    assert_eq!(confine("~other/x", &roots).unwrap(), "~other/x");
    assert!(
        !Refusal::OutsideRoots { roots: vec![] }
            .to_string()
            .is_empty()
    );
}

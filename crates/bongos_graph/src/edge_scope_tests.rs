use bongos_work_model::EdgeScope;

use crate::edge_scope::edge_scope_for;

#[test]
fn edge_scope_follows_the_setting() {
    assert_eq!(edge_scope_for(true), EdgeScope::Project);
    assert_eq!(edge_scope_for(false), EdgeScope::Siblings);
}

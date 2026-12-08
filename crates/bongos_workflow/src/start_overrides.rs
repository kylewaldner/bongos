//! The per-run overrides of a start: pass limits that only lower a route's declared bound, and
//! tiers that replace a node's declared tier. They are applied to the loaded definition, so
//! everything that reads the definition (the scheduler's bounds, model routing) sees them.

use bongos_workflow_model::definition::{Located, Target};
use bongos_workflow_model::{Definition, NodeTier, PassLimit};

/// Applies `pass_limits` and `node_tiers` to `definition`. `loop_bound` is the bound of a route
/// that declares none. A limit never raises a bound: the effective bound is the lower of the
/// declared one and the limit. A limit on a route the definition does not have, or a tier on a
/// node it does not have, is refused with a message naming it.
pub fn apply(
    definition: &mut Definition,
    pass_limits: &[PassLimit],
    node_tiers: &[NodeTier],
    loop_bound: u32,
) -> Result<(), String> {
    for limit in pass_limits {
        let mut found = false;
        if let Some(node) = definition
            .nodes
            .iter_mut()
            .find(|node| node.name == limit.from)
        {
            for route in &mut node.routes {
                let to_it = match &route.to {
                    Some(Target::One(to)) => *to == limit.to,
                    Some(Target::Many(many)) => many.contains(&limit.to),
                    None => false,
                } || route.fan_out.as_ref().is_some_and(|fan| fan.to == limit.to);
                if to_it {
                    found = true;
                    let declared = route.max_passes.unwrap_or(loop_bound);
                    route.max_passes = Some(declared.min(limit.max));
                }
            }
        }
        if !found {
            return Err(format!(
                "The pass limit names the route from '{}' to '{}', which the workflow does not have.",
                limit.from, limit.to
            ));
        }
    }
    for replaced in node_tiers {
        let Some(node) = definition
            .nodes
            .iter_mut()
            .find(|node| node.name == replaced.node)
        else {
            return Err(format!(
                "The node tier names the node '{}', which the workflow does not have.",
                replaced.node
            ));
        };
        let line = node.tier.as_ref().map_or(node.line, |tier| tier.line);
        node.tier = Some(Located {
            value: replaced.tier.clone(),
            line,
        });
    }
    Ok(())
}

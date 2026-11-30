//! Writes the pins and exemptions of a rebalance into `definitions/lanes/lanes.toml` as `[[pin]]`
//! and `[[exempt]]` tables, keeping the rest of the file as it is.

use anyhow::{Result, anyhow};
use bongos_graph_model::rebalance::LaneRules;
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

/// `text` (the lane table) with a `[[pin]]` for each pin of `rules` and an `[[exempt]]` for each
/// exemption, after the ones it has.
pub fn with_rules(text: &str, rules: &LaneRules) -> Result<String> {
    let mut document: DocumentMut = text
        .parse()
        .map_err(|error| anyhow!("the lane table does not parse: {error}"))?;
    for pin in &rules.pins {
        let mut table = Table::new();
        table["task"] = value(pin.task.clone());
        if let Some(lane) = &pin.lane {
            table["lane"] = value(lane.clone());
        }
        if let Some(kind) = &pin.kind {
            table["kind"] = value(kind.clone());
        }
        push(&mut document, "pin", table)?;
    }
    for exempt in &rules.exempt {
        let mut table = Table::new();
        if !exempt.tags.is_empty() {
            table["tags"] = value(strings(&exempt.tags));
        }
        if !exempt.tasks.is_empty() {
            table["tasks"] = value(strings(&exempt.tasks));
        }
        push(&mut document, "exempt", table)?;
    }
    Ok(document.to_string())
}

fn strings(items: &[String]) -> Array {
    items.iter().map(String::as_str).collect()
}

fn push(document: &mut DocumentMut, name: &str, table: Table) -> Result<()> {
    let item = document
        .entry(name)
        .or_insert(Item::ArrayOfTables(ArrayOfTables::new()));
    item.as_array_of_tables_mut()
        .ok_or_else(|| anyhow!("`{name}` in the lane table is not a list of [[{name}]] tables"))?
        .push(table);
    Ok(())
}

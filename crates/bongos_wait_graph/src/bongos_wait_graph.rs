//! The wait graph: what every waiting thing is waiting on. Its settings and the writer that
//! collects facts from the registered sources and publishes a snapshot per project.

mod explain;
mod explain_command;
mod settings;
mod writer;

pub use bongos_wait_graph_model::{GraphSnapshot, ItemRef, OwnerEdge, WaitArrival};
pub use explain::{Explanation, OFF_TEXT, explain, find_item, waiting_items};
pub use explain_command::{Explain, register};
pub use settings::WaitGraphSettings;
pub use writer::{Clock, EdgeSource, WaitGraph, arrival_line, system_clock};

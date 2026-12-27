//! Pure model for scratch buffers: names, output chunking, trimming and
//! the quit notice. No editor, clock or file dependencies.

pub mod chunks;
pub mod id;
pub mod kill;
pub mod limit;
pub mod mode;
pub mod names;
pub mod notice;
pub mod recency;
pub mod restore;
pub mod row;
pub mod settings;
pub mod show;
pub mod trim;

pub use id::BufferId;
pub use kill::{Answer, KillCheck, KillPlan, KillPrompt};
pub use limit::{HiddenFile, over_limit, release_plan};
pub use mode::ModeName;
pub use recency::Recency;
pub use restore::RestoreRecord;
pub use row::{Activity, Location};
pub use settings::BuffersSettings;
pub use show::ShowRule;

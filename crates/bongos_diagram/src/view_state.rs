//! The per-user view state of diagrams: the zoom and pan of each diagram a person looked at,
//! kept in `<data dir>/diagram/state/<task id>.json` so a tab opens where it was left. The file
//! holds one entry per diagram slug. Keys this version does not know are kept when the file is
//! written again. A missing or unreadable file means the defaults, and the next change writes
//! the file again whole. Writes go to a temporary file that is renamed over the old one. The
//! file also keeps whether each diagram showed its minimap, how focus mode was left in the task (the
//! shares of its panes and whether the strip showed) and what a click on a box opens in a review.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use bongos_diagram_model::layout::Point;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use settings::DiagramReviewClickMode;

use crate::paint::ViewportTransform;
use crate::view::clamp_zoom;

/// How long after the last change of the view it is written.
pub const SAVE_DEBOUNCE: Duration = Duration::from_millis(500);

/// Held across each read and write of a state file, so two tabs of one task do not lose each
/// other's entry.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Where one diagram was looked at: its zoom and the top-left corner of the viewport, in diagram
/// units.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagramViewState {
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
    /// Whether the minimap showed; `None` when it was never toggled, which leaves it to the
    /// `diagram.minimap` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minimap: Option<bool>,
    /// Keys of newer versions, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for DiagramViewState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            pan_x: 0.0,
            pan_y: 0.0,
            minimap: None,
            extra: Map::new(),
        }
    }
}

impl DiagramViewState {
    pub fn of(transform: &ViewportTransform) -> Self {
        Self {
            zoom: transform.zoom,
            pan_x: transform.pan.x,
            pan_y: transform.pan.y,
            minimap: None,
            extra: Map::new(),
        }
    }

    /// The transform this state stands for; a value that is not a number, or a zoom out of range,
    /// falls back to the default or the nearest limit.
    pub fn transform(&self) -> ViewportTransform {
        let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
        ViewportTransform::new(
            Point::new(finite(self.pan_x), finite(self.pan_y)),
            clamp_zoom(self.zoom),
        )
    }
}

/// The shares of the canvas, code and note panes of focus mode when nothing was saved.
pub const DEFAULT_FOCUS_PROPORTIONS: [f64; 3] = [0.2, 0.45, 0.35];
/// The smallest share a pane of focus mode is given back.
const MIN_FOCUS_PROPORTION: f64 = 0.02;

/// How focus mode was left in a task: the shares of its canvas, code and note panes, and whether
/// the canvas showed the strip.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FocusViewState {
    pub focus_proportions: Vec<f64>,
    pub strip_shown: bool,
    /// Keys of newer versions, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for FocusViewState {
    fn default() -> Self {
        Self {
            focus_proportions: DEFAULT_FOCUS_PROPORTIONS.to_vec(),
            strip_shown: true,
            extra: Map::new(),
        }
    }
}

impl FocusViewState {
    /// The shares of the canvas, code and note panes, summing to 1; the defaults when the saved
    /// ones are not three positive numbers.
    pub fn proportions(&self) -> [f64; 3] {
        let saved = &self.focus_proportions;
        if saved.len() != 3
            || saved
                .iter()
                .any(|share| !(share.is_finite() && *share >= MIN_FOCUS_PROPORTION))
        {
            return DEFAULT_FOCUS_PROPORTIONS;
        }
        let sum: f64 = saved.iter().sum();
        [saved[0] / sum, saved[1] / sum, saved[2] / sum]
    }
}

/// A mode this version does not know reads as none, so it does not cost the rest of the file.
fn lenient_mode<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<DiagramReviewClickMode>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// The file of one task: the state of each of its diagrams, by slug.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskViewState {
    pub diagrams: BTreeMap<String, DiagramViewState>,
    /// How focus mode was left; `None` when it never was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<FocusViewState>,
    /// What a click on a box opens in a review of this task; `None` when it was never set, which
    /// leaves it to the `diagram.review_click_mode` setting.
    #[serde(
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_mode"
    )]
    pub review_click_mode: Option<DiagramReviewClickMode>,
    /// Keys of newer versions, written back as they were read.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The file of the task `task_id` in `state_dir`. Characters that cannot be in a file name
/// become `_`.
pub fn state_path(state_dir: &Path, task_id: &str) -> PathBuf {
    let name: String = task_id
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let name = if name.is_empty() || name.chars().all(|c| c == '.') {
        "_".to_string()
    } else {
        name
    };
    state_dir.join(format!("{name}.json"))
}

/// The directory of the state files when nothing else is chosen.
pub fn default_state_dir() -> PathBuf {
    paths::data_dir().join("diagram").join("state")
}

/// Reads the file at `path`; a missing file gives the defaults, and so does one that is not valid.
pub fn read(path: &Path) -> TaskViewState {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            log::warn!("ignoring the view state {}: {error}", path.display());
            TaskViewState::default()
        }),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("could not read the view state {}: {error}", path.display());
            }
            TaskViewState::default()
        }
    }
}

/// The state of the diagram `slug` in the file at `path`, the defaults when it has none.
pub fn read_diagram(path: &Path, slug: &str) -> DiagramViewState {
    read(path).diagrams.remove(slug).unwrap_or_default()
}

/// Sets the entry of `slug` in the file at `path` to where `transform` is, keeping the other
/// entries and every key it does not know, and writes the file. Makes the directory.
pub fn write(path: &Path, slug: &str, transform: &ViewportTransform) -> std::io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = read(path);
    let entry = state.diagrams.entry(slug.to_string()).or_default();
    entry.zoom = transform.zoom;
    entry.pan_x = transform.pan.x;
    entry.pan_y = transform.pan.y;
    write_whole(path, &state)
}

/// Sets whether the minimap of the diagram `slug` shows in the file at `path`, keeping the zoom
/// and pan and every other entry and key. Makes the directory.
pub fn write_minimap(path: &Path, slug: &str, shown: bool) -> std::io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = read(path);
    state.diagrams.entry(slug.to_string()).or_default().minimap = Some(shown);
    write_whole(path, &state)
}

/// How focus mode was left in the task of the file at `path`; the defaults when it never was.
pub fn read_focus(path: &Path) -> FocusViewState {
    read(path).focus.unwrap_or_default()
}

/// Sets how focus mode was left (`proportions` of the canvas, code and note panes, `None` to keep
/// the saved ones, and whether the strip shows) in the file at `path`, keeping every other entry
/// and key, in one atomic write.
pub fn write_focus(
    path: &Path,
    proportions: Option<[f64; 3]>,
    strip_shown: bool,
) -> std::io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = read(path);
    let focus = state.focus.get_or_insert_with(FocusViewState::default);
    if let Some(proportions) = proportions {
        focus.focus_proportions = proportions.to_vec();
    }
    focus.strip_shown = strip_shown;
    write_whole(path, &state)
}

/// What a click on a box opens in a review of the task of the file at `path`; `None` when it was
/// never set (or the file does not say a mode this version knows).
pub fn read_click_mode(path: &Path) -> Option<DiagramReviewClickMode> {
    read(path).review_click_mode
}

/// Sets what a click on a box opens in a review in the file at `path`, keeping every other entry
/// and key. Makes the directory.
pub fn write_click_mode(path: &Path, mode: DiagramReviewClickMode) -> std::io::Result<()> {
    let _guard = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut state = read(path);
    state.review_click_mode = Some(mode);
    write_whole(path, &state)
}

/// Writes `state` whole to `path` through a temporary file. Makes the directory.
fn write_whole(path: &Path, state: &TaskViewState) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(state).map_err(std::io::Error::other)?;
    text.push('\n');
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    bongos_work_model::files::write_atomic(path, text.as_bytes())
}

//! The parent of the view tests that run an engine: its children share the engine's test world
//! ([`bongos_workflow::test_world`]), its definitions and the scripted runner.

use std::fs;
use std::path::{Path, PathBuf};

use bongos_work_model::store::Task;
use bongos_work_model::{Kind, TaskFile, TodoState};
use bongos_workflow::{RunsView, WorkflowsSettings};
use bongos_workflow::engine::{EngineRunner, WorkflowEngine};
use bongos_workflow::lifecycle::{Lifecycle, RunStatus, StartRequest};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::test_world::*;
use bongos_workflow_model::{LayerDirs, NodeKey, UnattendedChoice, UnattendedSource};
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

#[path = "gates_tests.rs"]
mod gates_tests;
#[path = "picker_tests.rs"]
mod picker_tests;
#[path = "run_view_tests.rs"]
mod run_view_tests;
#[path = "runs_panel_tests.rs"]
mod runs_panel_tests;
#[path = "surface_tests.rs"]
mod surface_tests;

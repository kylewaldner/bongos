//! Tests of `heal: promote` with fake seams, a fake HOME and a fake data directory.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use anyhow::Result;
use bongos_supervision_model::FileSet;
use bongos_workflow_model::{Layer, LayerDirs};
use tempfile::TempDir;

use crate::heal::heal_promote::{
    CHOICE_QUESTION, NOTHING_TO_PROMOTE, PromoteChoice, PromoteHeal, PromoteOutcome, diff,
    patch_path, promote,
};

struct Fake {
    choice: Option<PromoteChoice>,
    confirm: bool,
    asked: RefCell<Vec<String>>,
    diffs: RefCell<Vec<String>>,
    writes: RefCell<Vec<(PathBuf, String)>>,
    opened: RefCell<Vec<PathBuf>>,
}

impl Fake {
    fn new(choice: Option<PromoteChoice>, confirm: bool) -> Self {
        Self {
            choice,
            confirm,
            asked: RefCell::default(),
            diffs: RefCell::default(),
            writes: RefCell::default(),
            opened: RefCell::default(),
        }
    }
}

impl crate::heal::heal_promote::PromoteSeams for Fake {
    fn project_definition(&self, _: &str) -> Result<FileSet> {
        Ok(FileSet::new([(
            "workflow.toml",
            "name = \"build\"\nfixed = true\n",
        )]))
    }
    fn layer_definition(&self, _: &str, layer: Layer) -> Result<FileSet> {
        Ok(match layer {
            Layer::Shipped => FileSet::new([("workflow.toml", "name = \"build\"\n")]),
            _ => FileSet::default(),
        })
    }
    fn choose(&self, question: &str) -> Option<PromoteChoice> {
        self.asked.borrow_mut().push(question.to_string());
        self.choice
    }
    fn confirm(&self, diff: &str) -> bool {
        self.diffs.borrow_mut().push(diff.to_string());
        self.confirm
    }
    fn write(&self, path: &Path, text: &str) -> Result<()> {
        self.writes
            .borrow_mut()
            .push((path.to_path_buf(), text.to_string()));
        Ok(())
    }
    fn open(&self, path: &Path) -> Result<()> {
        self.opened.borrow_mut().push(path.to_path_buf());
        Ok(())
    }
}

fn heal(layer: Layer) -> PromoteHeal {
    PromoteHeal {
        workflow: "build".to_string(),
        layer,
        commit: Some("0123456789abcdef".to_string()),
    }
}

fn dirs(home: &TempDir) -> LayerDirs {
    LayerDirs {
        profile: Some(home.path().join(".bongos").join("workflows")),
        ..LayerDirs::default()
    }
}

#[test]
fn a_project_definition_has_nothing_to_promote_and_a_shipped_one_is_asked() {
    let (home, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let fake = Fake::new(None, true);
    let outcome = promote(&heal(Layer::Project), &dirs(&home), data.path(), &fake).unwrap();
    assert_eq!(
        outcome,
        PromoteOutcome::NotOffered(
            "this heal changed a project definition; there is nothing to promote".to_string()
        )
    );
    assert_eq!(NOTHING_TO_PROMOTE, outcome.message());
    assert!(fake.asked.borrow().is_empty());

    for layer in [Layer::Shipped, Layer::Profile] {
        let fake = Fake::new(None, true);
        let outcome = promote(&heal(layer), &dirs(&home), data.path(), &fake).unwrap();
        assert_eq!(outcome, PromoteOutcome::Dismissed);
        assert_eq!(
            fake.asked.borrow().as_slice(),
            ["Copy to your user-level workflows, or write a patch for the shipped default?"]
        );
    }
    assert_eq!(
        CHOICE_QUESTION,
        "Copy to your user-level workflows, or write a patch for the shipped default?"
    );
}

#[test]
fn copy_writes_into_the_user_level_folder_only_after_confirmation() {
    let (home, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let declined = Fake::new(Some(PromoteChoice::Copy), false);
    let outcome = promote(&heal(Layer::Shipped), &dirs(&home), data.path(), &declined).unwrap();
    assert_eq!(outcome, PromoteOutcome::Declined);
    assert!(declined.writes.borrow().is_empty());
    assert!(declined.diffs.borrow()[0].contains("+fixed = true"));

    let accepted = Fake::new(Some(PromoteChoice::Copy), true);
    let outcome = promote(&heal(Layer::Shipped), &dirs(&home), data.path(), &accepted).unwrap();
    let target = home.path().join(".bongos/workflows/build/workflow.toml");
    assert_eq!(outcome, PromoteOutcome::Copied(vec![target.clone()]));
    let writes = accepted.writes.borrow();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, target);
    assert_eq!(writes[0].1, "name = \"build\"\nfixed = true\n");
    assert!(accepted.opened.borrow().is_empty());
}

#[test]
fn patch_writes_the_named_file_under_the_data_dir_and_opens_it() {
    let (home, data) = (TempDir::new().unwrap(), TempDir::new().unwrap());
    let fake = Fake::new(Some(PromoteChoice::Patch), false);
    let outcome = promote(&heal(Layer::Shipped), &dirs(&home), data.path(), &fake).unwrap();
    let file = data.path().join("supervision/patches/build-01234567.patch");
    assert_eq!(file, patch_path(data.path(), "build", "0123456789abcdef"));
    assert_eq!(outcome, PromoteOutcome::Patched(file.clone()));
    let writes = fake.writes.borrow();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, file);
    assert!(writes[0].1.contains("+fixed = true"), "{}", writes[0].1);
    assert_eq!(fake.opened.borrow().as_slice(), [file]);
}

#[test]
fn the_diff_names_changed_lines_only() {
    let old = FileSet::new([("a", "x\ny\nz\n"), ("same", "s\n")]);
    let new = FileSet::new([("a", "x\nY\nz\n"), ("same", "s\n"), ("b", "n\n")]);
    let shown = diff(&old, &new);
    assert!(shown.contains("-y\n+Y\n"), "{shown}");
    assert!(shown.contains("--- /dev/null\n+++ b/b\n"), "{shown}");
    assert!(!shown.contains("same"), "{shown}");
    assert_eq!(diff(&old, &old), "");
}

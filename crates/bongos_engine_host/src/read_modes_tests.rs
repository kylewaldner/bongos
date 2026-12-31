//! The registry of read modes.

use anyhow::{Result, anyhow};
use bongos_project_repo::{StateReader, StateStore};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _, Global, Task, TestAppContext};

use crate::engine_host_tests::fixture;
use crate::{ReadExit, ReadModes, ReadProject};
use bongos_engine_protocol::exit::CommandOutput;

fn reader() -> (crate::engine_host_tests::Fixture, StateReader) {
    let fixture = fixture();
    let reader = StateStore::open_reader(fixture.location()).unwrap();
    (fixture, reader)
}

fn echo(args: &[String], reader: &StateReader, _cx: &mut App) -> Result<String> {
    let generation = reader.read(|read| read.generation())?;
    Ok(format!("echo {} at {generation}", args.join(" ")))
}

#[test]
fn read_exit_is_found_as_command_output_through_anyhow() {
    let error = anyhow::Error::new(ReadExit::message(2, "usage: nothing\n"));
    let found = error.downcast_ref::<CommandOutput>().unwrap();
    assert_eq!(found.code, 2);
    assert_eq!(found.stdout, "");
    assert_eq!(found.stderr, "usage: nothing\n");
    assert!(error.downcast_ref::<ReadExit>().is_some());
}

fn failing(_args: &[String], _reader: &StateReader, _cx: &mut App) -> Result<String> {
    Err(anyhow!("this mode fails"))
}

/// The end the test holds to let the asynchronous mode finish.
struct Gate(Option<oneshot::Receiver<()>>);

impl Global for Gate {}

fn after_the_gate(_args: &[String], _reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let gate = cx.update_global::<Gate, _>(|gate, _| gate.0.take());
    cx.spawn(async move |_| {
        gate.ok_or_else(|| anyhow!("the gate was taken already"))?
            .await
            .map_err(|_| anyhow!("the gate was dropped"))?;
        Ok("released".to_string())
    })
}

#[gpui::test]
async fn a_name_nothing_is_registered_under_runs_nothing(cx: &mut TestAppContext) {
    let (_fixture, reader) = reader();
    cx.update(|cx| {
        assert!(!ReadModes::is_registered("profile", cx));
        assert!(ReadModes::run("profile", &[], &reader, cx).is_none());
        ReadModes::register("status", echo, cx);
        assert!(ReadModes::is_registered("status", cx));
        assert!(ReadModes::run("profile", &[], &reader, cx).is_none());
    });
}

#[gpui::test]
async fn a_registered_mode_gets_its_arguments_and_the_reader_and_a_failure_comes_back(
    cx: &mut TestAppContext,
) {
    let (_fixture, reader) = reader();
    let task = cx.update(|cx| {
        ReadModes::register("profile", echo, cx);
        ReadModes::register("broken", failing, cx);
        let args = vec!["show".to_string(), "--json".to_string()];
        ReadModes::run("profile", &args, &reader, cx).expect("registered")
    });
    assert!(task.await.unwrap().starts_with("echo show --json at "));
    let broken = cx
        .update(|cx| ReadModes::run("broken", &[], &reader, cx))
        .expect("registered");
    assert_eq!(broken.await.unwrap_err().to_string(), "this mode fails");
}

#[gpui::test]
async fn an_asynchronous_mode_is_awaited_for_its_answer(cx: &mut TestAppContext) {
    let (_fixture, reader) = reader();
    let (open, gate) = oneshot::channel();
    let task = cx.update(|cx| {
        cx.set_global(Gate(Some(gate)));
        ReadModes::register_async("slow", after_the_gate, cx);
        ReadModes::run("slow", &[], &reader, cx).expect("registered")
    });
    cx.run_until_parked();
    open.send(()).unwrap();
    assert_eq!(task.await.unwrap(), "released");
}

#[gpui::test]
async fn the_project_a_mode_runs_for_is_kept_for_it(cx: &mut TestAppContext) {
    let (fixture, _reader) = reader();
    cx.update(|cx| {
        assert!(ReadProject::get(cx).is_none());
        ReadProject::set(fixture.location().clone(), cx);
        assert_eq!(ReadProject::get(cx).unwrap().id, "project-1");
    });
}

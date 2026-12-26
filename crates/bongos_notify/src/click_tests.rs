use std::path::PathBuf;
use std::sync::Mutex;

use bongos_notify_model::CommandError;

use super::*;

struct FakeRunner {
    fail_first: bool,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeRunner {
    fn new(fail_first: bool) -> Arc<Self> {
        Arc::new(Self {
            fail_first,
            calls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> Vec<(String, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        let mut calls = self.calls.lock().unwrap();
        calls.push((program.to_string(), args.to_vec()));
        if self.fail_first && calls.len() == 1 {
            Err(CommandError::NotFound)
        } else {
            Ok(())
        }
    }
}

#[test]
fn host_click_runs_the_exe_with_the_url() {
    let fake = FakeRunner::new(false);
    let runner: Arc<dyn CommandRunner> = fake.clone();
    let exe = PathBuf::from("/opt/bongos/bongos");
    assert!(host_click(&runner, &exe, "xdg-open", &Target::Lanes));
    assert_eq!(
        fake.calls(),
        [(
            "/opt/bongos/bongos".to_string(),
            vec!["bongos://notification/lanes".to_string()]
        )]
    );
}

#[test]
fn host_click_falls_back_to_the_system_opener_when_the_first_spawn_fails() {
    let fake = FakeRunner::new(true);
    let runner: Arc<dyn CommandRunner> = fake.clone();
    let exe = PathBuf::from("/opt/bongos/bongos");
    let target = Target::Run("r 1".into());
    assert!(host_click(&runner, &exe, "xdg-open", &target));
    let calls = fake.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1], ("xdg-open".to_string(), vec![target.url()]));
}

#[test]
fn a_click_spawns_detached_instead_of_running() {
    struct Spy(Mutex<Vec<&'static str>>);
    impl CommandRunner for Spy {
        fn run(&self, _: &str, _: &[String]) -> Result<(), CommandError> {
            self.0.lock().unwrap().push("run");
            Ok(())
        }
        fn spawn_detached(&self, _: &str, _: &[String]) -> Result<(), CommandError> {
            self.0.lock().unwrap().push("spawn_detached");
            Ok(())
        }
    }
    let spy = Arc::new(Spy(Mutex::new(Vec::new())));
    let runner: Arc<dyn CommandRunner> = spy.clone();
    assert!(host_click(
        &runner,
        Path::new("/opt/bongos/bongos"),
        "xdg-open",
        &Target::Lanes
    ));
    assert_eq!(*spy.0.lock().unwrap(), ["spawn_detached"]);
}

#[test]
fn the_headless_binary_is_replaced_by_its_sibling_gui_or_the_opener() {
    let headless = Path::new("/opt/bongos/bongos-headless");
    let sibling = PathBuf::from(format!(
        "/opt/bongos/bongos{}",
        std::env::consts::EXE_SUFFIX
    ));
    assert_eq!(gui_binary(headless, "xdg-open", |p| p == sibling), sibling);
    assert_eq!(
        gui_binary(headless, "xdg-open", |_| false),
        PathBuf::from("xdg-open")
    );
    let gui = Path::new("/opt/bongos/bongos");
    assert_eq!(gui_binary(gui, "xdg-open", |_| false), gui);
}

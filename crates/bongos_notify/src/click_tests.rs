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

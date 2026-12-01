//! Choosing the scheduler adapter that installs a profile's timers: the one the profile's
//! `expects.scheduler` names (a shipped adapter, or the project's own under the profile's
//! `schedulers/`, read from the confirmed copy), else the first shipped adapter for this
//! operating system whose `detect` commands all succeed.

use std::path::Path;

use bongos_project_profile_model::scheduler::{self, Adapter, parse_adapter};
use gpui::App;

use crate::confirmation::{ConfirmedCopy, Untrusted, untrusted_text};

pub fn init(_cx: &mut App) {}

/// Runs a command and says whether it exited 0. Injected so tests start no real tool.
pub type Runner<'a> = &'a dyn Fn(&[String]) -> bool;

/// The adapters of the project's own `schedulers/` that the confirmed copy holds.
pub const SCHEDULERS_FOLDER: &str = "schedulers";

/// Whether `adapter`'s `detect` commands all exit 0 (vacuously true with none).
pub fn available(adapter: &Adapter, run: Runner<'_>) -> bool {
    adapter.detect.iter().all(|argv| run(argv))
}

/// Starts `argv` with no input and no output and says whether it exited 0. Blocks until the
/// command ends, so call it off the main thread.
#[allow(clippy::disallowed_methods)]
pub fn run_detect(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The project's own adapter `name` from the confirmed copy: `Ok(None)` when the copy holds no
/// such file, an error when the copy's file does not match its record or is not a valid adapter.
pub fn own_adapter(copy: &ConfirmedCopy, name: &str) -> Result<Option<Adapter>, String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(format!("`{name}` is not a valid scheduler adapter name"));
    }
    let relative = format!("{SCHEDULERS_FOLDER}/{name}.toml");
    let path = match copy.trusted(&relative) {
        Ok(path) => path,
        Err(Untrusted::Missing) => return Ok(None),
        Err(why) => return Err(format!("{relative}: {}", untrusted_text(&why))),
    };
    read_adapter(&path, &relative).map(Some)
}

fn read_adapter(path: &Path, relative: &str) -> Result<Adapter, String> {
    let text = std::fs::read_to_string(path).map_err(|error| format!("{relative}: {error}"))?;
    parse_adapter(relative, &text).map_err(|problem| problem.to_string())
}

/// The adapter to install with. `own` finds the project's own adapter by name. `os` is
/// `std::env::consts::OS`.
pub fn select(
    expects: Option<&str>,
    os: &str,
    shipped: &[Adapter],
    own: &dyn Fn(&str) -> Result<Option<Adapter>, String>,
    run: Runner<'_>,
) -> Result<Adapter, String> {
    if let Some(name) = expects {
        if let Some(adapter) = shipped.iter().find(|adapter| adapter.name == name) {
            return Ok(adapter.clone());
        }
        return match own(name)? {
            Some(adapter) => Ok(adapter),
            None => Err(format!(
                "cannot install: the profile expects scheduler `{name}`, which is neither shipped \
                 nor in the profile's {SCHEDULERS_FOLDER} folder"
            )),
        };
    }
    let mut tried = Vec::new();
    for adapter in shipped.iter().filter(|adapter| adapter.os == os) {
        if available(adapter, run) {
            return Ok(adapter.clone());
        }
        tried.push(adapter.name.as_str());
    }
    let tried = if tried.is_empty() {
        format!("no adapter is shipped for {os}")
    } else {
        format!("tried {}", tried.join(", "))
    };
    Err(format!(
        "cannot install: no scheduler adapter is available on this machine ({tried})"
    ))
}

/// [`select`] with the shipped adapters, this machine's operating system and real commands.
pub fn select_here(expects: Option<&str>, copy: Option<&ConfirmedCopy>) -> Result<Adapter, String> {
    select(
        expects,
        std::env::consts::OS,
        &scheduler::shipped(),
        &|name| match copy {
            Some(copy) => own_adapter(copy, name),
            None => Ok(None),
        },
        &run_detect,
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use bongos_project_profile_model::scheduler::{Context, Slot, trigger_exec};
    use tempfile::TempDir;

    use super::*;

    fn none(_: &str) -> Result<Option<Adapter>, String> {
        Ok(None)
    }

    #[test]
    fn the_first_shipped_adapter_for_this_os_whose_detect_passes_is_chosen() {
        let shipped = scheduler::shipped();
        let seen = RefCell::new(Vec::new());
        let run = |argv: &[String]| {
            seen.borrow_mut().push(argv.join(" "));
            true
        };
        let chosen = select(None, "linux", &shipped, &none, &run).unwrap();
        assert_eq!(chosen.name, "systemd-user");
        assert_eq!(*seen.borrow(), ["systemctl --user show-environment"]);
        let chosen = select(None, "macos", &shipped, &none, &run).unwrap();
        assert_eq!(chosen.name, "launchd-agent");
    }

    #[test]
    fn no_adapter_available_lists_the_names_tried() {
        let shipped = scheduler::shipped();
        let error = select(None, "linux", &shipped, &none, &|_| false).unwrap_err();
        assert_eq!(
            error,
            "cannot install: no scheduler adapter is available on this machine (tried \
             systemd-user)"
        );
        let error = select(None, "freebsd", &shipped, &none, &|_| true).unwrap_err();
        assert!(
            error.contains("no adapter is shipped for freebsd"),
            "{error}"
        );
    }

    #[test]
    fn expects_names_a_shipped_or_an_own_adapter() {
        let shipped = scheduler::shipped();
        let never = |_: &[String]| -> bool { panic!("detect must not run") };
        let chosen = select(Some("launchd-agent"), "linux", &shipped, &none, &never).unwrap();
        assert_eq!(chosen.name, "launchd-agent");
        let mut custom = shipped[0].clone();
        custom.name = "mine".to_string();
        let own = |name: &str| Ok((name == "mine").then(|| custom.clone()));
        let chosen = select(Some("mine"), "linux", &shipped, &own, &never).unwrap();
        assert_eq!(chosen.name, "mine");
        let error = select(Some("other"), "linux", &shipped, &own, &never).unwrap_err();
        assert!(error.contains("`other`"), "{error}");
    }

    // A fake adapter whose commands are `sh -c` scripts that record their argv, run for real in
    // a temporary folder.
    #[test]
    fn a_fake_adapter_renders_files_and_commands_that_run_with_the_rendered_argv() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().display().to_string();
        let record = temp.path().join("record.txt");
        let text = r#"
schema = 1
name = "fake"
os = "linux"
detect = [["sh", "-c", "exit 0"]]
unit = "fake-{trigger}"
[[file]]
path = "{home}/units/{unit}.timer"
template = "{slots}\nCatchUp={catch_up}\n"
[slot]
at = "at {HH}:{MM}"
at_day = "on {Dow} at {HH}:{MM}"
every = "every {seconds}"
join = "\n"
[commands]
activate = [["sh", "-c", "for a in \"$@\"; do echo \"$a\" >> \"$0\"; done", "RECORD", "activate", "{unit}", "{file}"]]
deactivate = [["sh", "-c", "exit 0"]]
status = ["sh", "-c", "exit 0"]
enabled_pattern = "on"
next_pattern = "next (.+)"
"#
        .replace("RECORD", &record.display().to_string());
        let adapter = parse_adapter("fake.toml", &text).unwrap();
        assert!(available(&adapter, &run_detect));
        let context = Context {
            project: "0123456789ab".to_string(),
            project_name: "demo".to_string(),
            profile: "main".to_string(),
            trigger: "nightly".to_string(),
            exec: trigger_exec("/bin/true", "nightly", "0123456789ab"),
            slots: vec![
                Slot::At {
                    hour: 1,
                    minute: 2,
                    weekday: None,
                },
                Slot::At {
                    hour: 3,
                    minute: 4,
                    weekday: Some(2),
                },
            ],
            catch_up: false,
            home: home.clone(),
            xdg_config_home: format!("{home}/.config"),
            user: "tester".to_string(),
            uid: 1,
        };
        let rendered = adapter.render(&context).unwrap();
        assert_eq!(rendered.files.len(), 1);
        assert_eq!(
            rendered.files[0].contents,
            "at 01:02\non Tue at 03:04\nCatchUp=false\n"
        );
        assert_eq!(
            rendered.files[0].path,
            format!("{home}/units/fake-nightly.timer")
        );
        for argv in &rendered.activate {
            assert!(run_detect(argv));
        }
        let recorded = std::fs::read_to_string(&record).unwrap();
        assert_eq!(
            recorded,
            format!("activate\nfake-nightly\n{home}/units/fake-nightly.timer\n")
        );
    }

    // The shipped systemd adapter writes units that systemd itself accepts.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn the_shipped_systemd_units_pass_systemd_analyze_verify() {
        if which::which("systemd-analyze").is_err() {
            return;
        }
        let adapter = scheduler::shipped()
            .into_iter()
            .find(|adapter| adapter.name == "systemd-user")
            .unwrap();
        let temp = TempDir::new().unwrap();
        let home = temp.path().display().to_string();
        let program = which::which("true").unwrap().display().to_string();
        let context = Context {
            project: "0123456789ab".to_string(),
            project_name: "demo \"x\"".to_string(),
            profile: "main".to_string(),
            trigger: "nightly".to_string(),
            exec: vec![program, "trigger".to_string(), "fire".to_string()],
            slots: vec![
                Slot::At {
                    hour: 2,
                    minute: 30,
                    weekday: None,
                },
                Slot::At {
                    hour: 4,
                    minute: 0,
                    weekday: Some(6),
                },
            ],
            catch_up: true,
            home: home.clone(),
            xdg_config_home: format!("{home}/.config"),
            user: "tester".to_string(),
            uid: 1,
        };
        let rendered = adapter.render(&context).unwrap();
        let mut paths = Vec::new();
        for file in &rendered.files {
            let path = std::path::PathBuf::from(&file.path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &file.contents).unwrap();
            paths.push(path);
        }
        let output = std::process::Command::new("systemd-analyze")
            .arg("verify")
            .args(&paths)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

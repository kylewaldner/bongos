//! The service that captures the login shell's environment, merges it with the environment
//! bongos was started with, and applies the result.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use futures::{FutureExt as _, future::BoxFuture};
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use settings::{Settings as _, SettingsApplied, SettingsStore};
use util::shell_env::CaptureFailure;

use crate::{
    merge::{EnvMap, StartEnv, diff, merge},
    settings::ShellEnvSettings,
    state::{CaptureDriver, EnvSink, EnvStatus, ShellEnvState, ShellEnvironment},
};

/// How long the login shell has to print its environment.
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);

/// What the service takes from the machine, so that a test can give its own.
pub struct ServiceHooks {
    /// The folder the login shell starts in.
    pub home_dir: PathBuf,
    /// The login shell of the user's passwd entry.
    pub passwd_shell: Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>,
    /// A future that resolves when a capture has run out of time.
    pub deadline: Box<dyn Fn(&App) -> BoxFuture<'static, ()>>,
}

impl ServiceHooks {
    /// The home directory, passwd entry and clock of this machine.
    pub fn system() -> Self {
        Self {
            home_dir: util::paths::home_dir().clone(),
            passwd_shell: Arc::new(passwd_shell),
            deadline: Box::new(|cx| cx.background_executor().timer(CAPTURE_TIMEOUT).boxed()),
        }
    }
}

/// Starts the shell environment service: makes its [`ShellEnvironment`] the global one and runs
/// the first capture. It runs again on every settings Apply and whenever a load of the settings
/// changes `shell_environment`.
pub fn init(start: StartEnv, driver: Arc<dyn CaptureDriver>, sink: Arc<dyn EnvSink>, cx: &mut App) {
    init_with(start, driver, sink, ServiceHooks::system(), cx);
}

/// [`init`] with the given hooks.
pub fn init_with(
    start: StartEnv,
    driver: Arc<dyn CaptureDriver>,
    sink: Arc<dyn EnvSink>,
    hooks: ServiceHooks,
    cx: &mut App,
) {
    let environment = cx.new(|cx| {
        ShellEnvironment::new(
            ShellEnvState {
                generation: 0,
                status: EnvStatus::Waiting,
                shell: None,
                path: path_folders(&start.0),
                vars: Arc::new(start.0.clone()),
            },
            cx,
        )
    });
    ShellEnvironment::set_global(environment.clone(), cx);
    let service = cx.new(|cx| {
        let mut service = ShellEnvService {
            environment,
            start,
            driver,
            sink,
            hooks,
            generation: 0,
            last_settings: None,
            last_applied: SettingsApplied::get(cx),
            last_target: None,
            check_pending: false,
            run: None,
            _subscriptions: vec![
                cx.observe_global::<SettingsStore>(|this: &mut ShellEnvService, cx| {
                    this.schedule_check(cx)
                }),
                cx.observe_global::<SettingsApplied>(|this: &mut ShellEnvService, cx| {
                    this.schedule_check(cx)
                }),
            ],
        };
        let settings = ShellEnvSettings::get_global(cx).clone();
        service.start_run(settings, cx);
        service
    });
    cx.set_global(GlobalShellEnvService(service));
}

struct GlobalShellEnvService(#[allow(dead_code)] Entity<ShellEnvService>);

impl Global for GlobalShellEnvService {}

struct ShellEnvService {
    environment: Entity<ShellEnvironment>,
    start: StartEnv,
    driver: Arc<dyn CaptureDriver>,
    sink: Arc<dyn EnvSink>,
    hooks: ServiceHooks,
    generation: u64,
    /// The settings of the latest run.
    last_settings: Option<ShellEnvSettings>,
    /// The `SettingsApplied` count the latest check saw.
    last_applied: u64,
    /// The environment the latest finished run applied.
    last_target: Option<EnvMap>,
    /// A check of the settings is deferred to the end of this effect cycle.
    check_pending: bool,
    /// The latest run; replacing it drops an older run, its capture and the shell it started.
    run: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// What a run learned from the login shell.
struct Captured {
    shell: Option<PathBuf>,
    /// `None` when inheriting is off.
    outcome: Option<Result<EnvMap, CaptureFailure>>,
}

impl ShellEnvService {
    /// A settings load and an Apply arrive in the same effect cycle; checking once at its end
    /// makes them one run.
    fn schedule_check(&mut self, cx: &mut Context<Self>) {
        if self.check_pending {
            return;
        }
        self.check_pending = true;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| this.check(cx)).ok();
        });
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        self.check_pending = false;
        let settings = ShellEnvSettings::get_global(cx).clone();
        let applied = SettingsApplied::get(cx);
        if applied != self.last_applied || self.last_settings.as_ref() != Some(&settings) {
            self.last_applied = applied;
            self.start_run(settings, cx);
        }
    }

    fn start_run(&mut self, settings: ShellEnvSettings, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.last_settings = Some(settings.clone());
        self.environment.update(cx, |environment, cx| {
            let mut state = environment.state().clone();
            state.generation = generation;
            state.status = EnvStatus::Waiting;
            environment.set_state(state, cx);
        });

        let capture = if settings.inherit {
            let env_shell = self.start.0.get("SHELL").cloned();
            let passwd_shell = self.hooks.passwd_shell.clone();
            let driver = self.driver.clone();
            let home_dir = self.hooks.home_dir.clone();
            let deadline = (self.hooks.deadline)(cx);
            cx.background_spawn(async move {
                let Some(shell) =
                    login_shell(env_shell.as_deref(), &*passwd_shell, &|path| path.exists())
                else {
                    return Captured {
                        shell: None,
                        outcome: Some(Err(CaptureFailure::NoShell)),
                    };
                };
                let outcome = driver.capture(shell.clone(), home_dir, deadline).await;
                Captured {
                    shell: Some(shell),
                    outcome: Some(outcome),
                }
            })
        } else {
            Task::ready(Captured {
                shell: None,
                outcome: None,
            })
        };

        // Replacing the run drops the older one, and with it its capture task.
        self.run = Some(cx.spawn(async move |this, cx| {
            let captured = capture.await;
            this.update(cx, |this, cx| {
                this.finish(generation, &settings, captured, cx)
            })
            .ok();
        }));
    }

    fn finish(
        &mut self,
        generation: u64,
        settings: &ShellEnvSettings,
        captured: Captured,
        cx: &mut Context<Self>,
    ) {
        if generation != self.generation {
            return;
        }
        let (vars, status) = match captured.outcome {
            None => (None, EnvStatus::Off),
            Some(Ok(vars)) => (Some(vars), EnvStatus::Ready),
            Some(Err(failure)) => {
                log::warn!(
                    "capturing the environment of the login shell {:?} failed: {failure}",
                    captured.shell
                );
                (None, EnvStatus::Failed(failure))
            }
        };
        let target = merge(
            &self.start,
            vars.as_ref(),
            &settings.extra_paths,
            &|folder| folder.is_dir(),
        );

        // Only the variables this service owns are compared, so that a variable something else
        // set in the process since is left alone.
        let owned = self.last_target.as_ref().unwrap_or(&self.start.0);
        let mut current = self.sink.current();
        current.retain(|key, _| owned.contains_key(key) || target.contains_key(key));
        self.sink.apply(&diff(&current, &target, &self.start));

        let state = ShellEnvState {
            generation,
            status,
            shell: captured.shell,
            path: path_folders(&target),
            vars: Arc::new(target.clone()),
        };
        self.last_target = Some(target);
        self.environment
            .update(cx, |environment, cx| environment.set_state(state, cx));
    }
}

fn path_folders(vars: &EnvMap) -> Vec<PathBuf> {
    vars.get("PATH")
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default()
}

/// The [`CaptureDriver`] that starts the login shell and runs `bongos --printenv` in it.
pub struct LoginShellDriver;

impl CaptureDriver for LoginShellDriver {
    #[cfg(unix)]
    fn capture(
        &self,
        shell: PathBuf,
        directory: PathBuf,
        deadline: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<EnvMap, CaptureFailure>> {
        let printenv = match util::shell_env::current_printenv_path() {
            Ok(printenv) => printenv,
            Err(error) => {
                return futures::future::ready(Err(CaptureFailure::NotRun {
                    error: format!("{error:#}"),
                }))
                .boxed();
            }
        };
        let spec = util::shell_env::CaptureSpec {
            shell,
            args: Vec::new(),
            directory,
            printenv,
        };
        async move {
            util::shell_env::capture_with(spec, deadline)
                .await
                .map_err(|failure| match failure {
                    // The deadline is the service's, so the time it allowed is the one to report.
                    CaptureFailure::TimedOut { .. } => CaptureFailure::TimedOut {
                        after: CAPTURE_TIMEOUT,
                    },
                    failure => failure,
                })
        }
        .boxed()
    }

    #[cfg(not(unix))]
    fn capture(
        &self,
        shell: PathBuf,
        directory: PathBuf,
        _deadline: BoxFuture<'static, ()>,
    ) -> BoxFuture<'static, Result<EnvMap, CaptureFailure>> {
        async move {
            util::shell_env::capture(&shell, &[], &directory)
                .await
                .map_err(|error| CaptureFailure::NotRun {
                    error: format!("{error:#}"),
                })
        }
        .boxed()
    }
}

/// The login shell: `SHELL` when it names a file that exists, else the shell of the passwd entry,
/// else `SHELL` as it is.
pub(crate) fn login_shell(
    env_shell: Option<&str>,
    passwd_shell: &dyn Fn() -> Option<PathBuf>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let env_shell = env_shell
        .filter(|shell| !shell.is_empty())
        .map(PathBuf::from);
    if let Some(shell) = env_shell.as_ref().filter(|shell| exists(shell)) {
        return Some(shell.clone());
    }
    passwd_shell().or(env_shell)
}

/// The shell of the passwd entry of this process's user.
#[cfg(unix)]
pub fn passwd_shell() -> Option<PathBuf> {
    let buffer_length = match unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) } {
        length if length < 0 => 1024,
        length => length as usize,
    };
    let mut buffer: Vec<libc::c_char> = vec![0; buffer_length];
    let mut entry: std::mem::MaybeUninit<libc::passwd> = std::mem::MaybeUninit::uninit();
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    // SAFETY: `getuid` has no preconditions.
    let uid = unsafe { libc::getuid() };
    // SAFETY: the pointers are valid for the call, and `buffer` holds `buffer_length` bytes.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer_length,
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        log::warn!("no passwd entry for uid {uid} (status {status})");
        return None;
    }
    // SAFETY: `getpwuid_r` succeeded and set `result`, so it filled in the entry.
    let entry = unsafe { entry.assume_init() };
    if entry.pw_uid != uid || entry.pw_shell.is_null() {
        return None;
    }
    // SAFETY: `pw_shell` points to a NUL-terminated string in `buffer`, which is still alive.
    let shell = unsafe { std::ffi::CStr::from_ptr(entry.pw_shell) };
    let shell = shell.to_str().ok()?;
    (!shell.is_empty()).then(|| PathBuf::from(shell))
}

#[cfg(not(unix))]
pub fn passwd_shell() -> Option<PathBuf> {
    None
}

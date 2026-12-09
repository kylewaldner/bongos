//! Running the GitHub CLI, and what review mode knows about the CLI's state.
//!
//! [`GhCli`] is the real [`GitHub`]: every call runs `review.gh_command` as its own process, with
//! the arguments and standard input the request builders make, and reads the answer with the
//! response parsers. A comment body reaches the CLI only on standard input. A call that takes
//! longer than `review.gh_timeout_seconds` is killed and fails as [`GhError::Offline`].
//!
//! Bongos never reads, sets or logs a token: the CLI uses its own login and the environment bongos
//! was started with. The one exception is `GH_HOST`, which is removed, and every `gh api` call
//! names the host with `--hostname`, so a request can only go to github.com.
//!
//! [`GhStatusModel`] holds the [`GhStatus`] the banners show. It is set by `gh auth status` the
//! first time a call is [`track`]ed and by the outcome of every tracked call after that.
//! [`gh_client`] returns the client the app uses; [`set_gh_client`] replaces it (tests install a
//! fake).

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use bongos_review_model::github::{
    auth_status_request, fetch_pr_request, fetch_stack_requests, fetch_threads_request,
    new_thread_request, pr_comment_request, reply_request, set_resolved_request,
    submit_review_request,
};
use bongos_review_model::github_parse::{
    Operation, ParseError, parse_comment_url, parse_pr, parse_reply, parse_set_resolved,
    parse_stack, parse_threads,
};
use bongos_review_model::{
    Comment, GH_HOST, GhError, GhRequest, GhStatus, GitHub, NewThread, PrKey, PullRequest, RefName,
    StackEntry, Thread, Verdict, classify, classify_spawn_error,
};
use futures::future::{BoxFuture, Either, select};
use futures::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _, FutureExt as _};
use gpui::{App, AppContext as _, BackgroundExecutor, Context, Entity, EventEmitter, Global, Task};
use settings::Settings as _;
use util::command::{Stdio, new_command};

use crate::ReviewSettings;

/// Makes the future that ends a call when it completes, given the call's timeout.
pub type GhTimer = Arc<dyn Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync>;

/// The [`GitHub`] that runs the GitHub CLI.
#[derive(Clone)]
pub struct GhCli {
    command: String,
    timeout: Duration,
    timer: GhTimer,
}

impl GhCli {
    /// Runs `command` (a program name looked up on `PATH`, or a path), ending a call when the
    /// future `timer` makes for `timeout` completes.
    pub fn new(
        command: impl Into<String>,
        timeout: Duration,
        timer: impl Fn(Duration) -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            command: command.into(),
            timeout,
            timer: Arc::new(timer),
        }
    }

    /// The CLI and timeout of the `review` settings, timed by `executor`.
    pub fn from_settings(settings: &ReviewSettings, executor: BackgroundExecutor) -> Self {
        Self::new(
            settings.gh_command.clone(),
            Duration::from_secs(u64::from(settings.gh_timeout_seconds.max(1))),
            move |timeout| executor.timer(timeout).boxed(),
        )
    }

    /// Runs one request and returns its standard output.
    fn run(&self, request: GhRequest) -> BoxFuture<'static, Result<String, GhError>> {
        run_gh(
            self.command.clone(),
            with_hostname(request),
            self.timeout,
            self.timer.clone(),
        )
        .boxed()
    }

    fn run_parsed<T: Send + 'static>(
        &self,
        request: GhRequest,
        parse: impl FnOnce(&str) -> Result<T, ParseError> + Send + 'static,
    ) -> BoxFuture<'static, Result<T, GhError>> {
        let run = self.run(request);
        async move { Ok(parse(&run.await?)?) }.boxed()
    }

    fn run_done(&self, request: GhRequest) -> BoxFuture<'static, Result<(), GhError>> {
        self.run(request).map(|result| result.map(|_| ())).boxed()
    }
}

/// Adds `--hostname github.com` to a `gh api` request, so neither `GH_HOST` nor the CLI's
/// default host can send it elsewhere.
fn with_hostname(mut request: GhRequest) -> GhRequest {
    if request.args.first().map(String::as_str) == Some("api") {
        request
            .args
            .splice(1..1, ["--hostname".to_string(), GH_HOST.to_string()]);
    }
    request
}

async fn run_gh(
    command: String,
    request: GhRequest,
    timeout: Duration,
    timer: GhTimer,
) -> Result<String, GhError> {
    let GhRequest { args, stdin: body } = request;
    let mut child = new_command(&command)
        .args(&args)
        .env_remove("GH_HOST")
        .stdin(if body.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| classify_spawn_error(error.kind()))?;

    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let finished = {
        let work = async {
            let write = async move {
                if let (Some(mut pipe), Some(body)) = (stdin, body) {
                    // A CLI that exits without reading its input closes the pipe; its exit status
                    // says what went wrong, so a failed write is not an error of its own.
                    pipe.write_all(body.as_bytes()).await.ok();
                    pipe.close().await.ok();
                }
            };
            let ((), out, err) = futures::join!(write, read_all(stdout), read_all(stderr));
            (out, err, child.status().await)
        };
        match select(pin!(work), timer(timeout)).await {
            Either::Left((finished, _)) => Some(finished),
            Either::Right(((), _)) => None,
        }
    };
    let Some((stdout, stderr, status)) = finished else {
        child.kill().ok();
        child.status().await.ok();
        return Err(GhError::Offline);
    };

    let io_error = |error: std::io::Error| {
        GhError::Other(format!("could not read the GitHub CLI: {}", error.kind()))
    };
    let status = status.map_err(io_error)?;
    let stdout = stdout.map_err(io_error)?;
    let stderr = stderr.map_err(io_error)?;
    if status.success() {
        Ok(stdout)
    } else {
        Err(classify(status.code(), &stderr))
    }
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

impl GitHub for GhCli {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        self.run_done(auth_status_request())
    }

    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>> {
        let request = fetch_pr_request(&key);
        self.run_parsed(request, move |json| parse_pr(key, json))
    }

    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>> {
        self.run_parsed(fetch_threads_request(&key), parse_threads)
    }

    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: RefName,
        head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>> {
        let [below, above] = fetch_stack_requests(&key, &base_ref, &head_ref);
        let below = self.run_parsed(below, parse_stack);
        let this = self.clone();
        async move {
            let mut entries = below.await?;
            entries.extend(this.run_parsed(above, parse_stack).await?);
            Ok(entries)
        }
        .boxed()
    }

    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>> {
        self.run_parsed(reply_request(&thread_id, &body), parse_reply)
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.run_parsed(set_resolved_request(&thread_id, resolved), move |json| {
            parse_set_resolved(json, resolved).map(|_| ())
        })
    }

    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.run_parsed(new_thread_request(&key, &thread), |json| {
            parse_comment_url(Operation::NewThread, json)
        })
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        self.run_parsed(pr_comment_request(&key, &body), |json| {
            parse_comment_url(Operation::PrComment, json)
        })
    }

    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.run_parsed(
            submit_review_request(&key, &commit, verdict, &body),
            |json| parse_comment_url(Operation::SubmitReview, json),
        )
    }
}

/// The client set with [`set_gh_client`], if any.
#[derive(Default)]
struct GhClientOverride(Option<Arc<dyn GitHub>>);

impl Global for GhClientOverride {}

/// The client review mode uses: the one set with [`set_gh_client`], or else a [`GhCli`] for the
/// current `review` settings.
pub fn gh_client(cx: &App) -> Arc<dyn GitHub> {
    if let Some(client) = cx
        .try_global::<GhClientOverride>()
        .and_then(|client| client.0.clone())
    {
        return client;
    }
    Arc::new(GhCli::from_settings(
        ReviewSettings::get_global(cx),
        cx.background_executor().clone(),
    ))
}

/// Replaces the client review mode uses; `None` goes back to the CLI of the settings.
pub fn set_gh_client(client: Option<Arc<dyn GitHub>>, cx: &mut App) {
    cx.set_global(GhClientOverride(client));
}

/// Emitted by [`GhStatusModel`] when the status changes, with the new status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GhStatusChanged(pub GhStatus);

/// Whether the GitHub CLI can be used, as far as review mode knows.
#[derive(Debug, Default)]
pub struct GhStatusModel {
    /// `None` until a call has said something about the CLI.
    status: Option<GhStatus>,
    /// Whether `gh auth status` was started.
    checked: bool,
    /// The number of the last tracked call started.
    last_started: u64,
    /// The number of the call the status comes from.
    last_applied: u64,
}

impl EventEmitter<GhStatusChanged> for GhStatusModel {}

struct GlobalGhStatus(Entity<GhStatusModel>);

impl Global for GlobalGhStatus {}

impl GhStatusModel {
    /// The app's status, made on first use.
    pub fn global(cx: &mut App) -> Entity<Self> {
        if let Some(status) = cx.try_global::<GlobalGhStatus>() {
            return status.0.clone();
        }
        let status = cx.new(|_| Self::default());
        cx.set_global(GlobalGhStatus(status.clone()));
        status
    }

    /// The app's status without making the model, or `None` when no call has finished.
    pub fn current(cx: &App) -> Option<GhStatus> {
        cx.try_global::<GlobalGhStatus>()?.0.read(cx).status
    }

    /// The status, or `None` before any call has finished.
    pub fn status(&self) -> Option<GhStatus> {
        self.status
    }

    /// Says the CLI is in `status`, as a call that just finished would, for tests of the views.
    #[cfg(test)]
    pub(crate) fn set_status_for_test(&mut self, status: GhStatus, cx: &mut Context<Self>) {
        self.checked = true;
        let call = self.start_call();
        self.finish_call(call, Some(status), cx);
    }

    fn start_call(&mut self) -> u64 {
        self.last_started += 1;
        self.last_started
    }

    /// Applies what call number `call` said about the CLI. A call started before the one the
    /// status comes from is older news and changes nothing.
    fn finish_call(&mut self, call: u64, status: Option<GhStatus>, cx: &mut Context<Self>) {
        let Some(status) = status else {
            return;
        };
        if call <= self.last_applied {
            return;
        }
        self.last_applied = call;
        if self.status != Some(status) {
            self.status = Some(status);
            cx.emit(GhStatusChanged(status));
            cx.notify();
        }
    }
}

/// What a call's outcome says about the CLI: a success means it is ready, and an error about
/// the CLI (not about the request) gives its status.
fn status_of<T>(result: &Result<T, GhError>) -> Option<GhStatus> {
    match result {
        Ok(_) => Some(GhStatus::Ready),
        Err(error) => error.status(),
    }
}

/// Runs a call of the app's client and updates the [`GhStatusModel`] from its outcome. The first
/// tracked call also runs `gh auth status` once. Status updates follow the order the calls
/// started in, whatever order they finish in.
pub fn track<T: Send + 'static>(
    call: BoxFuture<'static, Result<T, GhError>>,
    cx: &mut App,
) -> Task<Result<T, GhError>> {
    let model = GhStatusModel::global(cx);
    if !model.read(cx).checked {
        model.update(cx, |model, _| model.checked = true);
        let auth = gh_client(cx).auth_status();
        track_one(&model, auth, cx).detach();
    }
    track_one(&model, call, cx)
}

fn track_one<T: Send + 'static>(
    model: &Entity<GhStatusModel>,
    call: BoxFuture<'static, Result<T, GhError>>,
    cx: &mut App,
) -> Task<Result<T, GhError>> {
    let number = model.update(cx, |model, _| model.start_call());
    let running = cx.background_executor().spawn(call);
    // A call still running does not keep the status alive.
    let model = model.downgrade();
    cx.spawn(async move |cx| {
        let result = running.await;
        let status = status_of(&result);
        model
            .update(cx, |model, cx| model.finish_call(number, status, cx))
            .ok();
        result
    })
}

//! The process modes of the `github` word as typed requests. [`GithubCall::of`] reads clap's
//! [`GithubWord`] once into the [`GithubRequest`]s the mode sends: the raw arguments of
//! `dispatch`, `finish`, `verify-job`, `cache-key`, `cache-budget`, `cache-prune`, `cache-place`,
//! `cache-fit` and `warm` are read as they always were (the parsers of `bongos_hosted` for the
//! last seven), so a usage error says what it said. [`GithubCall::run`] then runs the mode.

use bongos_hosted::warm_job::Phase;
use bongos_hosted_model::acted::Actor;
use bongos_hosted_model::github_request::{GithubRequest, GiveBackOrder};
use serde_json::Value;

use super::{
    EXIT_DONE, Env, ExitClass, GithubWord, Outcome, ProjectRef, github_branch, github_dispatch,
    github_job,
};

/// A process mode of the `github` word with its arguments read.
#[derive(Debug)]
pub(super) enum GithubCall {
    /// `job`: one hosted job of a lane kind in the foreground.
    Job {
        kind: String,
        firing: Option<String>,
    },
    /// `branch`: one branch of a fan-out, its [`GithubRequest::Branch`].
    Branch(GithubRequest),
    /// `evidence`: the evidence record of a run, its id checked.
    Evidence {
        run: String,
    },
    /// `dispatch`, `verify-job`, `release` and `clear-pause`: one request a host answers, under
    /// the label of its verb.
    InHost(GithubRequest),
    /// `finish`: the give-back of the job the workflow ran.
    Finish(GithubRequest),
    CacheKey(GithubRequest),
    CacheBudget(GithubRequest),
    CachePrune(GithubRequest),
    /// `cache-place`, with the index of the keyed cache this process makes ready.
    CachePlace(GithubRequest, usize),
    /// `cache-fit`, with the index of the keyed cache this process measures.
    CacheFit(GithubRequest, usize),
    /// `warm`, with the phase this process runs.
    Warm(GithubRequest, Phase),
}

impl GithubCall {
    /// The process mode `word` names, or `None` for a verb that is not one (`requirements`,
    /// `status`, `prepare`, `generate-files` and the set up words). `Err` is a usage error's text.
    /// The actor of `release` and `clear-pause` is read from `env`'s variables.
    pub(super) fn of(word: &GithubWord, env: &dyn Env) -> Option<Result<GithubCall, String>> {
        let call = match word {
            GithubWord::Job { kind, firing } => match kind {
                Some(kind) => Ok(GithubCall::Job {
                    kind: kind.clone(),
                    firing: firing.clone(),
                }),
                None => Err("github job needs --kind <hosted lane kind>".to_string()),
            },
            GithubWord::Dispatch { args } => dispatch_request(args).map(GithubCall::InHost),
            GithubWord::Branch {
                request,
                round,
                index,
            } => match (request, round, index) {
                (Some(request), Some(round), Some(index)) => {
                    Ok(GithubCall::Branch(GithubRequest::Branch {
                        request: request.clone(),
                        round: *round,
                        index: *index,
                    }))
                }
                _ => Err(github_branch::USAGE.to_string()),
            },
            GithubWord::Evidence { run } => bongos_hosted::evidence::check_run_id(run)
                .map(|()| GithubCall::Evidence { run: run.clone() })
                .map_err(|text| format!("github evidence: {text}")),
            GithubWord::Release { task, reason } => {
                Ok(GithubCall::InHost(GithubRequest::Release {
                    actor: Actor::from_vars(&|name| env.var(name)),
                    reason: reason.clone(),
                    task: task.clone(),
                }))
            }
            GithubWord::ClearPause { reason } => {
                Ok(GithubCall::InHost(GithubRequest::ClearPause {
                    actor: Actor::from_vars(&|name| env.var(name)),
                    reason: reason.clone(),
                }))
            }
            GithubWord::VerifyJob { args } => bongos_hosted::verify_job::parse_nonce(args)
                .map(|nonce| GithubCall::InHost(GithubRequest::VerifyJob { nonce })),
            GithubWord::CacheKey { args } => bongos_hosted::cache_words::parse_profile(args)
                .map(|profile| GithubCall::CacheKey(GithubRequest::CacheKey { profile })),
            GithubWord::CacheBudget { args } => {
                bongos_hosted::cache_words::parse_profile_of("cache-budget", args)
                    .map(|profile| GithubCall::CacheBudget(GithubRequest::CacheBudget { profile }))
            }
            GithubWord::CachePrune { args } => {
                bongos_hosted::cache_words::parse_profile_of("cache-prune", args)
                    .map(|profile| GithubCall::CachePrune(GithubRequest::CachePrune { profile }))
            }
            GithubWord::CachePlace { args } => {
                bongos_hosted::cache_place::parse_args(args).map(|(profile, index)| {
                    GithubCall::CachePlace(GithubRequest::CachePlace { profile }, index)
                })
            }
            GithubWord::CacheFit { args } => {
                bongos_hosted::cache_words::parse_profile_index_of("cache-fit", args).map(
                    |(profile, index)| {
                        GithubCall::CacheFit(GithubRequest::CacheFit { profile }, index)
                    },
                )
            }
            GithubWord::Warm { args } => bongos_hosted::warm_job::parse_args(args)
                .map(|(profile, phase)| GithubCall::Warm(GithubRequest::Warm { profile }, phase)),
            GithubWord::Finish { args } => finish_request(args).map(GithubCall::Finish),
            GithubWord::Requirements { .. }
            | GithubWord::Status { .. }
            | GithubWord::Prepare
            | GithubWord::GenerateFiles { .. }
            | GithubWord::SetUp { .. }
            | GithubWord::Regenerate { .. }
            | GithubWord::Switch { .. } => return None,
        };
        Some(call)
    }

    /// Runs the mode for `project`.
    pub(super) fn run(self, project: &ProjectRef, env: &dyn Env) -> Outcome {
        match self {
            GithubCall::Job { kind, firing } => {
                github_job::run(project, &kind, firing.as_deref(), env)
            }
            GithubCall::Branch(request) => github_branch::run(project, request, env),
            GithubCall::Evidence { run } => evidence(project, &run, env),
            GithubCall::InHost(request) => {
                let label = format!("bongos github {}", request.verb().as_str());
                github_dispatch::in_host(project, env, &label, request)
            }
            GithubCall::Finish(request) => github_dispatch::finish(project, request, env),
            GithubCall::CacheKey(request) => github_dispatch::cache_key(project, request, env),
            GithubCall::CacheBudget(request) => {
                github_dispatch::cache_budget(project, request, env)
            }
            GithubCall::CachePrune(request) => github_dispatch::cache_prune(project, request, env),
            GithubCall::CachePlace(request, index) => {
                github_dispatch::cache_place(project, request, index, env)
            }
            GithubCall::CacheFit(request, index) => {
                github_dispatch::cache_fit(project, request, index, env)
            }
            GithubCall::Warm(request, phase) => github_dispatch::warm(project, request, phase, env),
        }
    }
}

/// The request of `github dispatch [--report]`: one dispatcher pass, reported when asked.
fn dispatch_request(args: &[String]) -> Result<GithubRequest, String> {
    let mut report = false;
    for arg in args {
        match arg.as_str() {
            "--report" => report = true,
            other => {
                return Err(format!(
                    "github dispatch: unknown argument {other}; try --report"
                ));
            }
        }
    }
    Ok(GithubRequest::Dispatch { report })
}

/// The give-back of `github finish [--kind <kind>] [--class <end class>] [--until <unix seconds>]`:
/// `caller` `finish`, the outcome `--class` names (`runner-lost` unless given), and `kind` and
/// `until` laid out in the order their flags first appear ([`GiveBackOrder::Argv`]).
fn finish_request(args: &[String]) -> Result<GithubRequest, String> {
    let mut kind = None;
    let mut outcome = "runner-lost".to_string();
    let mut until = None;
    let mut until_first = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = |name: &str, value: Option<&String>| {
            value
                .cloned()
                .ok_or_else(|| format!("github finish: {name} needs a value"))
        };
        match arg.as_str() {
            "--kind" => kind = Some(value("--kind", args.next())?),
            "--class" => {
                let class = value("--class", args.next())?;
                if bongos_hosted::finish::parse_class(&class).is_none() {
                    return Err(format!(
                        "github finish: {class} is not an end class; try job-time-limit, \
                         cancelled, runner-lost or usage-limit"
                    ));
                }
                outcome = class;
            }
            "--until" => {
                let text = value("--until", args.next())?;
                let seconds = text
                    .parse::<u64>()
                    .map_err(|_| format!("github finish: --until {text} is not unix seconds"))?;
                if kind.is_none() && until.is_none() {
                    until_first = true;
                }
                until = Some(Some(seconds));
            }
            other => {
                return Err(format!(
                    "github finish: unknown argument {other}; try --kind, --class or --until"
                ));
            }
        }
    }
    Ok(GithubRequest::GiveBack {
        kind,
        caller: "finish".to_string(),
        outcome,
        until,
        order: GiveBackOrder::Argv { until_first },
    })
}

/// `github evidence <run>`: prints the evidence record of a run as it is, or says none was pushed
/// and exits 1. A run id that names no record is refused before any host is asked
/// ([`GithubCall::of`]).
fn evidence(project: &ProjectRef, run: &str, env: &dyn Env) -> Outcome {
    let answered = github_dispatch::in_host(
        project,
        env,
        "bongos github evidence",
        GithubRequest::Evidence {
            run: run.to_string(),
        },
    );
    if answered.code != EXIT_DONE {
        return answered;
    }
    let Ok(answer) = serde_json::from_str::<Value>(answered.stdout.trim()) else {
        return Outcome::fail(
            ExitClass::Protocol,
            "github evidence: the host's answer is not JSON",
        );
    };
    match answer["record"].as_str() {
        Some(record) if answer["found"] == true => Outcome {
            code: EXIT_DONE,
            stdout: record.to_string(),
            stderr: String::new(),
        },
        _ => Outcome::fail(
            ExitClass::Refused,
            format!("no evidence was pushed for run {run}"),
        ),
    }
}

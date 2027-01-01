use super::*;

/// What a parsed command asks for.
#[derive(Debug)]
pub(super) enum Command {
    Start(Value),
    Run(Value),
    LaneVerb {
        verb: LanesVerb,
        lane: Option<String>,
        json: bool,
        /// What a window or host is told.
        payload: Value,
    },
    HostStatus,
    HostStop {
        now: bool,
    },
    /// An extension command of the writer: `trigger`, `queue` or `pool`.
    Extension {
        namespace: &'static str,
        verb: &'static str,
        payload: Value,
        /// The request of a `github` command, which says how long its answer is waited for.
        github: Option<GithubRequest>,
        /// What to do when no process holds the writer.
        no_writer: NoWriter,
        /// The document the answer carries, for a command that lists.
        doc: Option<Doc>,
        /// Print the document as JSON instead of as text.
        json: bool,
    },
    /// A read mode of the app binary, whatever holds the writer.
    Read(Vec<String>),
    /// Cancels a workflow run in the live writer; with none, nothing is changed. `end` is the
    /// word of why the run ends (`job-time-limit`); `None` is a plain cancel.
    CancelRun {
        run: String,
        end: Option<String>,
    },
    /// Fires a trigger by hand in the live writer (the payload of `trigger fire`) and prints the
    /// writer's whole reply as JSON, so the caller reads the `outcome` and the claimed `run`. With
    /// no writer, nothing is fired.
    FireTrigger(Value),
}

/// What an extension command does with no process holding the writer.
#[derive(Debug, Clone)]
pub(super) enum NoWriter {
    /// Start an engine host, which holds the writer, and send to it.
    StartHost,
    /// Run the app's read mode with these arguments, starting nothing.
    Read(Vec<String>),
    /// Change nothing and say so.
    Refuse,
}

/// The documents a listing command prints: which key of the answer holds it, the schema it names
/// and the read mode that prints it with no writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Doc {
    Pools,
    Queue,
    Triggers,
}

impl Doc {
    pub(super) fn key(self) -> &'static str {
        match self {
            Doc::Pools => "status",
            Doc::Queue => "items",
            Doc::Triggers => "triggers",
        }
    }

    pub(super) fn schema(self) -> &'static str {
        match self {
            Doc::Pools => POOLS_SCHEMA,
            Doc::Queue => QUEUE_ITEMS_SCHEMA,
            Doc::Triggers => TRIGGERS_SCHEMA,
        }
    }

    pub(super) fn render(self, doc: &Value) -> String {
        match self {
            Doc::Pools => render_pools(doc),
            Doc::Queue => render_queue_items(doc),
            Doc::Triggers => render_triggers(doc),
        }
    }
}

pub(super) fn command_of(word: &Word, env: &dyn Env) -> Command {
    match word {
        Word::Lanes { verb } => match verb {
            LanesWord::Start {
                until,
                max_jobs,
                within,
                unattended,
                only_kind,
            } => Command::Start(json!({
                "until": until,
                "max_jobs": max_jobs,
                "within": within,
                "unattended": unattended.map(OnOff::text),
                "only_kind": only_kind,
            })),
            LanesWord::Stop { lane } => lane_verb(LanesVerb::Stop, lane.clone(), false),
            LanesWord::Pause { lane } => lane_verb(LanesVerb::Pause, Some(lane.clone()), false),
            LanesWord::Resume { lane } => lane_verb(LanesVerb::Resume, Some(lane.clone()), false),
            LanesWord::Status { json } => lane_verb(LanesVerb::Status, None, *json),
            LanesWord::DryRun { json, lane } => lane_verb(LanesVerb::DryRun, lane.clone(), *json),
            LanesWord::Pick { lane, json } => lane_verb(LanesVerb::Pick, Some(lane.clone()), *json),
        },
        Word::Run {
            workflow,
            task,
            queue,
            unattended,
        } => Command::Run(json!({
            "task_id": task,
            "workflow": workflow,
            "queue": queue,
            "unattended": unattended.map(OnOff::text),
        })),
        Word::Host { verb } => match verb {
            HostWord::Status => Command::HostStatus,
            HostWord::Stop { now } => Command::HostStop { now: *now },
        },
        // A run started this way is a hand-started run, never a lane run: nothing here names a
        // lane.
        Word::Trigger { verb } => match verb {
            TriggerWord::Fire { name, scheduled } => extension(
                "trigger",
                "fire",
                json!({ "name": name, "scheduled": scheduled }),
            ),
            TriggerWord::List { json } => {
                extension("trigger", "list", json!({})).listing(Doc::Triggers, *json, &[])
            }
        },
        Word::Queue { verb } => {
            match verb {
                QueueWord::Push {
                    queue,
                    fields,
                    unattended,
                    before,
                    after,
                    areas,
                    paths,
                } => extension(
                    "queue",
                    "push",
                    json!({
                        "queue": queue,
                        // Checked before this: a malformed field is a usage error.
                        "fields": parse_fields(fields).unwrap_or_default(),
                        "unattended": unattended.map(OnOff::text),
                        "before": before,
                        "after": after,
                        "areas": areas,
                        "paths": paths,
                    }),
                ),
                QueueWord::Link {
                    reference,
                    own,
                    before,
                    after,
                } => {
                    // Checked before this: a bad target is a usage error.
                    let mut payload = link_target(reference, *own, before, after, env)
                        .unwrap_or_else(|_| json!({}));
                    payload["before"] = json!(before);
                    payload["after"] = json!(after);
                    extension("queue", "link", payload).refusing()
                }
                QueueWord::List { queue, state, json } => {
                    let mut args = Vec::new();
                    if let Some(queue) = queue {
                        args.extend(["--queue".to_string(), queue.clone()]);
                    }
                    if let Some(state) = state {
                        args.extend(["--state".to_string(), state.clone()]);
                    }
                    extension("queue", "list", json!({ "queue": queue, "state": state }))
                        .listing_with(Doc::Queue, *json, args)
                }
                QueueWord::Requeue { item } => {
                    extension("queue", "requeue", json!({ "item": item })).refusing()
                }
                QueueWord::Close { item, reason } => {
                    extension("queue", "close", json!({ "item": item, "reason": reason }))
                        .refusing()
                }
            }
        }
        Word::Pool {
            verb: PoolWord::Status { json },
        } => extension("pool", "status", json!({})).listing(Doc::Pools, *json, &[]),
        Word::Profile { args } => Command::Read(
            std::iter::once("profile".to_string())
                .chain(args.clone())
                .collect(),
        ),
        Word::Ledger { args } => Command::Read(
            std::iter::once("ledger".to_string())
                .chain(args.clone())
                .collect(),
        ),
        // Taken by `hosted_setup_cli` before any command is made from this.
        Word::Project { .. } => Command::HostStatus,
        // The process modes of the word ([`github::GithubCall`]) are taken before this. The others
        // answer through the read mode, which asks the project's authority first.
        // `requirements`, `status` and `prepare` are the host commands of the word: the writer
        // serves them when there is one.
        Word::Github { verb } => {
            let args = verb.mode_args();
            let request = match verb {
                GithubWord::Requirements { json } => GithubRequest::Requirements { json: *json },
                GithubWord::Status { json } => GithubRequest::Status { json: *json },
                GithubWord::Prepare => GithubRequest::Prepare,
                _ => return Command::Read(args),
            };
            let mut command = github_extension(request);
            if let Command::Extension { no_writer, .. } = &mut command {
                *no_writer = NoWriter::Read(args);
            }
            command
        }
        Word::Wait {
            verb: WaitWord::Probe { run, lane, trigger },
        } => {
            // Exactly one is given: clap's group requires it.
            let target = match (run, lane, trigger) {
                (Some(run), _, _) => json!({ "run": run }),
                (_, Some(lane), _) => json!({ "lane": lane }),
                (_, _, trigger) => json!({ "trigger": trigger }),
            };
            // Named `wait probe` on the command line; the writer's verb is `probe_now`.
            let mut command = extension("wait", "probe", json!({ "target": target }));
            if let Command::Extension { payload, .. } = &mut command {
                payload["verb"] = json!("probe_now");
            }
            command
        }
        // The command line never names a person: the writer records these as from the command
        // line, and an overturn's change waits for `project: approve`.
        Word::Wait {
            verb: WaitWord::Answer { run, key, text },
        } => {
            let mut payload = json!({ "run": run, "text": text.join(" ") });
            if let Some(key) = key {
                payload["key"] = json!(key);
            }
            extension("wait", "answer", payload)
        }
        Word::Wait {
            verb: WaitWord::Unblock { run, key, text },
        } => {
            let mut payload = json!({ "run": run });
            if let Some(key) = key {
                payload["key"] = json!(key);
            }
            if !text.is_empty() {
                payload["text"] = json!(text.join(" "));
            }
            extension("wait", "unblock", payload)
        }
        Word::Wait {
            verb: WaitWord::Explain { item, json },
        } => {
            let mut command = extension("wait", "explain", json!({ "item": item }));
            if let Command::Extension { json: as_json, .. } = &mut command {
                *as_json = *json;
            }
            command
        }
        Word::Checks { verb } => verb.command(None),
        Word::Records { verb } => verb.command(),
        Word::Decision { verb } => match verb {
            DecisionWord::Accept { id } => extension("decision", "accept", json!({ "id": id })),
            DecisionWord::Overturn { id, option } => extension(
                "decision",
                "overturn",
                json!({ "id": id, "option": option }),
            ),
        },
    }
}

pub(super) fn extension(
    namespace: &'static str,
    verb: &'static str,
    mut payload: Value,
) -> Command {
    payload["verb"] = json!(verb);
    Command::Extension {
        namespace,
        verb,
        payload,
        github: None,
        no_writer: NoWriter::StartHost,
        doc: None,
        json: false,
    }
}

impl Command {
    /// A listing: with no writer the read mode prints the document and nothing starts. The read
    /// mode is named like the namespace's document; `extra` are the arguments after its name.
    pub(super) fn listing(self, doc: Doc, as_json: bool, extra: &[&str]) -> Command {
        self.listing_with(
            doc,
            as_json,
            extra.iter().map(ToString::to_string).collect(),
        )
    }

    pub(super) fn listing_with(
        mut self,
        doc: Doc,
        as_json: bool,
        mut args: Vec<String>,
    ) -> Command {
        if let Command::Extension {
            no_writer,
            doc: shown,
            json,
            ..
        } = &mut self
        {
            let mode = match doc {
                Doc::Pools => "pools",
                Doc::Queue => "queues",
                Doc::Triggers => "triggers",
            };
            args.retain(|arg| arg != "--json");
            args.insert(0, mode.to_string());
            *no_writer = NoWriter::Read(args);
            *shown = Some(doc);
            *json = as_json;
        }
        self
    }

    /// A change that needs a writer: with none nothing is changed and no host starts.
    pub(super) fn refusing(mut self) -> Command {
        if let Command::Extension { no_writer, .. } = &mut self {
            *no_writer = NoWriter::Refuse;
        }
        self
    }
}

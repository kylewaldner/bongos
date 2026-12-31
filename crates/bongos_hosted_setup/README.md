# bongos_hosted_setup

The window-independent half of `github: set up`, `github: regenerate workflows` and
`github: switch`, and of the proof a person gives for them and for `project: hand over authority`.
The command-line words (`bongos github set-up`, `regenerate`, `switch` and `bongos project
hand-over`, in `bongos_engine_cli`) run these over the app's read mode `hosted-setup`; the window
uses the same plan and apply code.

Every example below uses invented names: the project repository `example-org/example-repo`, the
workflow host `example-org/example-lanes`.

## What the crate does

- **Plan** (`plan`): reads the project's declarations and the repositories, writes nothing, and
  answers a document with the files a set up or a regenerate would write (each as new, changed,
  unchanged, edited by hand or kept), the steps still pending, the requirements that fail, the last
  verify and the statement a person signs. A set up that changes nothing lists `Nothing to change.`
- **Set up and regenerate apply** (`apply`, `set_up`, `git_writes`): writes the generated workflow
  files with real git, through the forge. A workflow host that is another repository gets them on
  the branch `bongos/workflows` and one pull request; the project repository itself gets a push to
  its default branch. A rerun changes nothing that is already right, leaves files edited by hand
  alone and finishes the steps a first run left pending after the pull request merged (disabling
  the dispatcher and the timer, creating the timer environment). A set up then dispatches the
  verify and waits for its record on a clock the caller passes in, or only dispatches it with
  `--no-wait`. Set up never turns a switch on.
- **Requirements**: after the writes, the secrets, repositories, merge methods, workflow files,
  environment and last verify are checked again. No secret value is ever read.
- **Switch** (`switch`, `switch_mode`): turns one switch of `definitions/github/github.toml` on or
  off as one commit, then makes the workflows follow it (enabled while `dispatch` or
  `health_actions` is on). `dispatch` stays off until a verify passed.
- **Project hand over** (`person`, and the engine host's `authority-handoff` commands): moves a
  project's authority between `local` and `github`. The word asks the engine host for the
  statement of the handoff to `github`; when the host says "this project's authority is `github`"
  it asks for the one to `local`. `--to local|github` names the direction and exits 2 when the
  project is under that system already.

## The proof model

Every write is made on a person's signed proof of the plan's statement (the project, the verb, the
definitions commit, the digest of the plan, the state it replaces and a nonce). The plan is never
trusted from the command line: the apply reads the signed line from its standard input (never an
argument), makes the plan again, and refuses with `the project or a repository changed since the
plan; run the command again` when the statement now is not the signed one.

- **Paired proof from a listed key.** Chat agents are never confined, so under the shipped defaults
  (`[approval] require_confined_agents` on) this machine's own key may not sign. The person pairs:
  the word prints a pairing request, the person pastes it on another machine that holds their key
  (`project: confirm pairing`) and pastes the response back. The line verifies only when its key
  is in the project's `[approval] paired_key_ids` and the project's approvers trust it under the
  pinned root. The mode line says `proof: weaker (paired from another machine)`. A landed hand
  over audits as that approver's paired approval.
- **Run marker refusal.** A process that carries a run marker (`BONGOS_RUN_ID` and the other
  markers) is a job, and a job is never the person: every word refuses before the plan, the
  listing, the question or `--dry-run`, with `Refused: this command runs inside a bongos job (run
  <id>); a job is never the person.`
- **Chained minted key refusal.** A job may mint a key into the approvers chain and sign with it,
  and start the apply child itself. The apply checks the line against the project's pin, its
  definitions and the repositories, never the child's environment or arguments, and agents always
  count as unconfined there, so a key that is not listed in `paired_key_ids` is refused with
  `Refused: agents are unconfined and key <id> is not in this project's paired keys ([approval]
  paired_key_ids).` A missing line is refused with `no signed proof line on standard input`. A
  refused attempt writes nothing.
- `--yes` skips only the `[y/N]` question. The proof is always acquired.

## Exit codes of the words

| Code | Meaning |
| --- | --- |
| 0 | Done, and every checkable requirement passes. |
| 1 | Refused (on standard error, nothing written), declined, a step failed, or a requirement is missing. |
| 2 | Usage, or the project is not found. |
| 3 | The read mode or the proof's process did not start; nothing was written. |
| 4 | The answer is not as expected: the plan of the read mode is not JSON, or the host's answer to `project hand-over` is not what it should be. |
| 5 | Nothing failed but something waits: the open pull request and the files it carries, a pending step, or a verify that has not answered. |

`github requirements` exits 1 while a requirement is missing and 0 once none is.

## Settings

`github_lanes.setup.headless` (on by default) turns the words on. `api_attempts`,
`api_timeout_seconds`, `files_wait_seconds`, `verify_wait_seconds`, `poll_seconds` and
`handoff_statement_seconds` bound the forge calls, the waits and the life of a handoff statement. `verify_wait_seconds` is
optional: unset, the wait for the verify record is the verify job's timeout
(`timing.verify_minutes`) plus ten minutes.

## Tests

The scenario test in `src/scenario_tests.rs` runs the real words over the real plan, apply and
proof code with a fake forge on local bare repositories, a fake key store, a fake pairing terminal
and clocks that only move when the code sleeps: first use with a pull request, the merge and the
rerun, a switch, a regenerate that changes nothing and one that changes one file, the
requirements, and a job's attempts (a run marker, this machine's key, a minted key, the apply
child started directly). The hand over word runs against the real engine host in the
`bongos_authority` tests.

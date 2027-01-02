# Bongos

Bongos is an Emacs-shaped Kotlin IDE and a hard fork of Zed, licensed GPL-3.0-or-later. Zed's code in this repository is ours to delete, rename and rewrite.

- The harness scripts are in `script/bongos/`. Use them instead of raw cargo, and run `. script/bongos/env.sh` first.
- Unified features (off by default): `BONGOS_UNIFIED_FEATURES=1` makes every cargo command use the workspace-wide feature set (`CARGO_UNSTABLE_FEATURE_UNIFICATION`, `CARGO_RESOLVER_FEATURE_UNIFICATION=workspace`, and `RUSTC_BOOTSTRAP=1`, which cargo needs for the unstable setting).
- Use it when many differently shaped cargo commands (different `-p` sets, the app build, the whole-workspace test build) share one target directory; otherwise each shape compiles much of the workspace again under new artifact hashes. With it on, test builds of any subset reuse one whole-workspace test build, the app build forms one more family, and clippy stays separate. The first build after flipping the switch in either direction recompiles everything.
- Side effects of unified features: `RUSTC_BOOTSTRAP=1` is also read by rustc and some build scripts, so a few dependencies (anyhow, thiserror, proc-macro2, cap-primitives, cap-std, io-extras, system-interface) enable code paths meant for nightly compilers. The app's own dependency features change slightly (gpui gains `font-kit` and `windows-manifest`, nix gains a few modules, prettyplease gains `verbatim`). `cargo build -p <a dependency that is not a workspace member>` silently builds nothing.
- `build`, `test`, `test-all` and `check` print one line saying unified features are on. Release bundles (`bundle-linux`, `bundle-mac`) and `stock-build` never use it. Dependency-graph checks (the `no_webrtc` rule, `cargo_meta_file`) and `generate-licenses` run without it (`cargo_plain` in `lib.sh`).
- `.config/nextest.toml` has no retries by default, except for a block of tests known to be flaky on a loaded machine (each with its reason in a comment). A test in that block that fails and then passes on a retry is shown as `FLAKY` in nextest's output and counted in `passed` and in the final `flaky=N` of the `test` and `test-all` summary line; the run stays green. Fix the test and remove it from the block when you can. A new entry needs a reason. The timing tests are not run by `test` and `test-all` (see Timing tests).
- Faster dev builds on Linux: `env.sh` links x86_64 Linux builds with mold when `mold` is installed (`CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER` names a wrapper `env.sh` writes once to `$BONGOS_WORKSPACE/bin/bongos-mold-linker`, the same path for every checkout; the linker setting leaves `.cargo/config.toml`'s rustflags in place) and sets the dev profile's `split-debuginfo` to `off` (no `.dwo` files; backtraces keep file and line). Opt out with `BONGOS_NO_MOLD=1` and `BONGOS_KEEP_SPLIT_DEBUGINFO=1`; like `BONGOS_UNIFIED_FEATURES`, these count only when set to exactly `1`. `BONGOS_NO_DEBUGINFO=1` (the same rule; set by the hosted CI jobs) builds dev and test with no debug info instead of line tables, which halves the whole-suite test target. Dev builds also skip the git HEAD rerun watch of the `bongos` and `cli` build scripts (`BONGOS_SKIP_GIT_HEAD_WATCH`, so a commit no longer rebuilds them and the embedded commit sha may be stale); export `BONGOS_SKIP_GIT_HEAD_WATCH=0` before sourcing `env.sh` to opt out, and the release scripts unset it. Release bundles and `stock-build` export `BONGOS_RELEASE_BUILD=1` and are unchanged. Switching either one in a target directory recompiles it once.
- Never run a Zed or bongos binary with the real `HOME`.
- Every `gh` command names `--repo kylewaldner/bongos`.
- Commit messages are lowercase plain English with no prefix, no trailing period, and no `Co-Authored-By` or AI trailer.
- Stage specific files, never `git add -A`.
- Delegate work to subagents through the `model-routing` skill instead of doing it inline, and invoke it before the first delegation of a session.
- Never pick a Claude model ID from memory. Defaults and examples use the newest Claude family (Claude 5: `claude-fable-5-1`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`). If a task needs another ID, ask; do not guess an older one.
- Settings sections: a sourced section of `assets/settings/default.json` is edited in its source file under `assets/sources/settings/`, then `script/bongos/assemble-settings` runs to rewrite `default.json`; a direct `default.json` edit of a sourced section fails `check`. Inherited sections (no source file) are still edited in `default.json`. Deleting a source does not remove its span from `default.json`; the section then reads as inherited.

# Where a feature's shared pieces go

A feature adds its own files and edits no file that every feature shares by hand.

- **Settings keys.** A feature's `default.json` section lives in `assets/sources/settings/<key>.json` and `script/bongos/assemble-settings` writes it into `assets/settings/default.json` (see "Settings sections" above for the rules and for inherited sections). `check` runs it with `--check`.
- **Emacs keys.** Add a binding to the Linux keymap only. Put a real macOS difference in `assets/sources/keymaps/emacs-macos-overrides.json`, then run `script/bongos/emacs-macos-keymap`; `check` runs it with `--check`.
- **Commands behind a setting.** Hide and show a feature's actions with `command_palette_hooks::FeatureGate` (`FeatureGate::new(id, types, shown).install(cx)`; `install_once` when the setting is not watched) and answer a key-bound action while the feature is off with `register_gated_action`. Never write a `sync_palette` or `say_off` function of your own; `script/bongos/shared-files-check` counts them outside `crates/command_palette_hooks` and fails on a new one.
- **Crates.** The workspace `members` holds `"crates/*"`, so a new crate under `crates/` needs no `members` entry (only `[workspace.dependencies]` if other crates use it). An explicit `"crates/<name>"` entry fails `shared-files-check`; nested or out-of-tree members (`crates/refineable/derive_refineable`, `tooling/perf`) stay listed.
- **The settings importer.** The literal in `settings_content()` of `crates/settings/src/vscode_import.rs` ends with `..Default::default()`, so a new settings key needs no edit there. The check fails when the tail is gone.
- **Untracked folders.** A leftover folder under `crates/` without a `Cargo.toml` (what git leaves after a branch switch removed a crate that held ignored build files) stops cargo in that checkout, because the `crates/*` glob must read a manifest in every folder. Delete the folder. The check also fails on a tracked folder with no `Cargo.toml`.

`script/bongos/shared-files-check <repository root>` runs these checks and its self-test is `script/bongos/fixtures/shared_files_check_test.py`; both run from `check`.

# Rust coding guidelines

* Prioritize code correctness and clarity. Speed and efficiency are secondary priorities unless otherwise specified.
* Do not write organizational or comments that summarize the code. Comments should only be written in order to explain "why" the code is written in some way in the case there is a reason that is tricky / non-obvious.
* Prefer implementing functionality in existing files unless it is a new logical component. Avoid creating many small files.
* Claude is the one agent runtime; a module is added when it has something to register, never as an empty placeholder (`script/bongos/retired-code-check`, run by `check`, fails on Codex variants and on an empty exported `pub fn init(_cx: &mut App) {}` in a bongos crate).
* Avoid using functions that panic like `unwrap()`, instead use mechanisms like `?` to propagate errors.
* Be careful with operations like indexing which may panic if the indexes are out of bounds.
* Never silently discard errors with `let _ =` on fallible operations. Always handle errors appropriately:
  - Propagate errors with `?` when the calling function should handle them
  - Use `.log_err()` or similar when you need to ignore errors but want visibility
  - Use explicit error handling with `match` or `if let Err(...)` when you need custom logic
  - Example: avoid `let _ = client.request(...).await?;` - use `client.request(...).await?;` instead
* When implementing async operations that may fail, ensure errors propagate to the UI layer so users get meaningful feedback.
* Never create files with `mod.rs` paths - prefer `src/some_module.rs` instead of `src/some_module/mod.rs`.
* When creating new crates, prefer specifying the library root path in `Cargo.toml` using `[lib] path = "...rs"` instead of the default `lib.rs`, to maintain consistent and descriptive naming (e.g., `gpui.rs` or `main.rs`).
* Avoid creative additions unless explicitly requested
* Use full words for variable names (no abbreviations like "q" for "queue")
* Use variable shadowing to scope clones in async contexts for clarity, minimizing the lifetime of borrowed references.
  Example:
  ```rust
  executor.spawn({
      let task_ran = task_ran.clone();
      async move {
          *task_ran.borrow_mut() = true;
      }
  });
  ```

# Timers in tests

* In GPUI tests, prefer GPUI executor timers over `smol::Timer::after(...)` when you need timeouts, delays, or to drive `run_until_parked()`:
  - Use `cx.background_executor().timer(duration).await` (or `cx.background_executor.timer(duration).await` in `TestAppContext`) so the work is scheduled on GPUI's dispatcher.
  - Avoid `smol::Timer::after(...)` for test timeouts when you rely on `run_until_parked()`, because it may not be tracked by GPUI's scheduler and can lead to "nothing left to run" when pumping.

# Timing tests

* A test that asserts wall-clock time under about 30 s belongs in the perf set. Add it to all three copies of the filter in `.config/nextest.toml` (the `perf-timing` override of the default profile, `default-filter` of `[profile.gate]` negated, and `default-filter` of `[profile.perf]`), with a reason in the comment above them. `script/bongos/test` and `test-all` run the `gate` profile, which skips the perf set, so a timing test never fails a merge gate on a busy machine.
* `cargo nextest run --profile perf` runs only the perf set, one test at a time, best of 3 (a failing test is retried twice), and writes `target/nextest/perf/junit.xml` under the repository root, even when `CARGO_TARGET_DIR` points elsewhere. `BONGOS_NEXTEST_PROFILE=perf script/bongos/test-all` does the same through the script.
* Any other test does not depend on real time: inject a clock, or use the GPUI executor's timers and fake clock (see Timers in tests).
* Wait on events (a pid file, a log line, a channel), never on sleeps used as barriers.
* Keep real budgets only in `perf_` tests, measured as the best of several runs.
* Never delete, `#[ignore]` or loosen a budget without measured numbers.

## Every surface is a buffer

A new box is anything the user can see, switch to or kill: a view, a list, a log, a settings page. Each one is a buffer:

* It has a major mode registered through `bongos_buffers_core::modes`.
* It is shown through `LiveBuffers` (`bongos_buffers_core::live`), as a `BufferKind` or as a `SurfaceItem` wrapping its view (`bongos_buffers_core::surface`).
* Code finds its view by type through `workspace::buffers::surface` (with `show_surface` and `close_surface`), not through a dock lookup.
* It is listed in `crates/bongos/src/zed/surface_inventory_tests.rs`, which fails on an unlisted item type.
* There is no docked `Panel`, no `WorkspaceSidebar`, and no list of your own of what is open: `LiveBuffers` is the one answer to what is open.

The test `claude_md_states_the_every_surface_is_a_buffer_rule` keeps this section in place.

## Engine wiring

* `bongos_registry` holds `Registry` (thread-safe, copy-on-write snapshots), `LocalRegistry` (single-threaded) and `Slot`/`LocalSlot` (at most one entry). Extension points are instances of these, never statics.
* Each engine crate has one context, a struct set as a `Global` (for example `EngineExtensions` in `bongos_workflow/src/extensions.rs`, `ProjectHooks` in `bongos_project_repo/src/project_hooks.rs`), with one typed field per registration point.
* `register_*` functions are one-line wrappers over the context's field.
* No static registries: no `static` `Mutex`, `RwLock`, `OnceLock` or `LazyLock` around a `Vec`, an `Option` of a `dyn`, or a `*Hooks`, `*Sources`, `*Exporters`, `*Systems`, `*Overrides` or `*Registry` type.
* Code without an `App` takes a snapshot of the registry (copy-on-write) passed in.
* The engine list is `bongos_engine_start::engine_parts` (`crates/bongos_engine_start/src/engine_parts.rs`). Each `Part` has a `role()` (`PartRole` `Both`, `Window` or `Host`), a `group()` (`PartGroup` `Core`, `Services`, `Engines`, `Extensions`, `Ui`; the orders are monotone by group) and `requires()` (parts that must start earlier, checked by `require`). A new start-up call becomes a `Part` in `WINDOW_ORDER` or `HOST_ORDER`, not a call in `main.rs`.
* The guard is `script/bongos/engine-wiring-check` (run from `script/bongos/check`). It counts `globals` and `static_registries` per crate against `script/bongos/engine-wiring-baseline`; the counts only go down.

The test `claude_md_states_the_engine_wiring_section` keeps this section in place.

## Hosted set up and the forge

Hosted set up runs as one session with a front end, so the window and the headless path share it:

* The session code lives in `crates/bongos_hosted_setup`; a front end only shows its steps and answers its prompts. Never write a second set up flow.
* GitHub is reached only through the `Forge` trait (`crates/bongos_forge`), from the `bongos_hosted*` crates. Never spawn `gh` there; `script/bongos/forge-check` guards this.
* Out of scope, and still spawning `gh` themselves: `bongos_work_engine` (`pr_watch`), `bongos_review` (`gh_command`), `bongos_unattended` (`run_checks`), `bongos_authority` (`pull_request`) and `bongos_workflow` (the wait node).
* Tests use `FakeForge` through the `test-support` feature of `bongos_forge`, enabled only under `[dev-dependencies]`. Extend `FakeForge` instead of writing another `Forge` impl.

The test `claude_md_states_the_one_set_up_session_rule` keeps this section in place.

# Test support

Three shared crates hold what tests need in common; they are used as dev-dependencies only.

* `bongos_test_window`: one call (`app_with_window` with `Options`) builds the app state, a fake file system with the given files, a project and a painted workspace window; `open` opens a file in an editor, `paint` redraws, and `FakeItem` is a workspace item with save outcomes and counters.
* `bongos_test_support`: isolated real git repositories (`git::TempRepo`) and a fake HTTP server over the fake HTTP client (`http`); it needs no `gpui`.
* `bongos_keymap_tests`: the keymap tables (one row per binding asserted, `src/tables/`), the window-driven keymap tests and `census.toml`, which gives the number of distinct keymap queries each table must make at least.

Crates keep their fakes behind a `test-support` feature, never enabled in a normal build:

* `bongos_project_repo::test_support`: `FakeAuthority` (a configurable authority system over the local one, built with methods such as `shared`, `remote_main`, `down`, `backups`, `refresh_fails`), `FakeState` (a shared state that loses swaps and records writes), and helpers for a project location, a state writer and state records.
* `bongos_checks::test_support::fakes`: `FakeTaskSource`, `FakeRuns` and `NoRuns`, `FakeQueue` (the flaky-test fix queue) and `FakeRegistryRepo`, each built with `with_*` methods.

The rule: use the shared bootstrap, the shared fake, or add a row to a keymap table. When a fake lacks a behavior, extend it with a builder method instead of writing a new impl of the trait. `script/bongos/test-support-check` (part of `script/bongos/check`) counts the leftovers (`*_keymap_tests.rs` files, `AppState::test`, `MultiWorkspace::test_new`, `LoadThemes::JustBase`, and test impls of `AuthoritySystem`, `TaskSource`, `FlakyQueue`, `RegistryRepo`) against the ceilings in `script/bongos/test-support-ceilings.toml`; a count above its ceiling fails, and a count below it asks for the ceiling to be lowered.

# Shared core helpers

`crates/bongos_core` holds the helpers several bongos crates need. It names no UI, settings or bongos crate. Use it instead of writing a new copy:

* `fs`: atomic file writes (`write_atomic` and its checked and option forms), `create_atomic` and `write_if_absent`.
* `ids`: new ids (UUID v7) and slugs.
* `paths`: data-directory paths (`project_hex`, `checkout_cache_dir`) and `expand_home`.
* `cancel`: `CancelToken`, a flag that stops work early and a future that resolves when it is set.
* `time`: the `Clock` and `AsyncClock` traits, `SystemClock`, `FakeClock` (with the `test-support` feature), `Timestamp`, duration parsing, the age and duration formatters and the `serde_as` forms.
* `process`: `ProcessIdentity` (pid plus start time), `start_time`, `process_is`, `pid_exists` and `pid_alive`.
* `lock`: lock files held by a process (`LockFile`, `LockGuard`).
* `jsonl`: JSON lines files, append and read.

The guard `script/bongos/core-helpers-check` fails on a new copy of one of these (see its ceilings in `script/bongos/core-helpers-ceilings`). Lowering a ceiling, after a copy is removed, is done in `core-helpers-ceilings`.

# Engine protocol

`crates/bongos_engine_protocol` holds the wire types of the engine host's protocol, free of the host's own dependencies, and the typed client that speaks them:

* The wire messages: the `hello` and the `request` (`ServerMessage` and the rest of `wire`). The `github` verb types, `GithubVerb` and `GithubRequest`, live in `crates/bongos_hosted_model/src/github_request.rs`.
* `CommandOutput` (what a command prints and returns) and `ExitClass` (the exit codes of the command line).
* The typed client (`client`, Unix only) and the host file, locations and records list the CLI and the host share.

Engine hosts speak the typed protocol only. Do not hand-build `"message": "hello"` or `"message": "request"` JSON, and do not read `payload["verb"]` (with `.as_str`, `==` or `!=`) outside the crate, except in the spots the guard allowlists. `bongos_engine_host` does not depend on `bongos_engine_cli`. Exit-code literals in the CLI crates stay under their ceilings: use `ExitClass`.

The guards `script/bongos/engine-protocol-check` and `script/bongos/engine-protocol-ceilings` fail on a new copy of one of these; `script/bongos/check` runs them.

# One git and gh layer

`bongos_git` is the only way to run `git` or `gh`: `GitCommand` with a named `EnvPolicy` (for example `EnvPolicy::PLAIN`) for git, `GhCommand` with `Credentials` for gh. `run_blocking` (and `GitCommand::run_blocking`) is never called on the main thread; use a background task. Tests use `bongos_test_support::git` and `bongos_git::testing::hostile_child`. The guard `script/bongos/git-layer-check` (part of `script/bongos/check`) fails on any raw git or gh spawn, or `GH_TOKEN` env write, outside `crates/bongos_git/` and `crates/bongos_test_support/src/git.rs`; every ceiling in `script/bongos/git-layer-ceilings` is 0.

# Integrations and server installs

* A new HTTP integration builds on `bongos_integration_core` (the loopback URL, endpoint resolution, redirect policy and response size limit) and publishes an `IntegrationStatus`.
* Markdown structure comes from `bongos_markdown_model`; `bongos_notion_model` does not use `pulldown_cmark`.
* A language server download goes through `bongos_server_install`, not `pinned::ensure_installed`; `bongos_java` and `bongos_terraform` do not depend on `bongos_kotlin`.

`script/bongos/integration-core-check` (part of `script/bongos/check`) enforces these; its self-test is `script/bongos/fixtures/integration_core_check_test.py`.

# GPUI

GPUI is a UI framework which also provides primitives for state and concurrency management.

## Context

Context types allow interaction with global state, windows, entities, and system services. They are typically passed to functions as the argument named `cx`. When a function takes callbacks they come after the `cx` parameter.

* `App` is the root context type, providing access to global state and read and update of entities.
* `Context<T>` is provided when updating an `Entity<T>`. This context dereferences into `App`, so functions which take `&App` can also take `&Context<T>`.
* `AsyncApp` and `AsyncWindowContext` are provided by `cx.spawn` and `cx.spawn_in`. These can be held across await points.

## `Window`

`Window` provides access to the state of an application window. It is passed to functions as an argument named `window` and comes before `cx` when present. It is used for managing focus, dispatching actions, directly drawing, getting user input state, etc.

## Entities

An `Entity<T>` is a handle to state of type `T`. With `thing: Entity<T>`:

* `thing.entity_id()` returns `EntityId`
* `thing.downgrade()` returns `WeakEntity<T>`
* `thing.read(cx: &App)` returns `&T`.
* `thing.read_with(cx, |thing: &T, cx: &App| ...)` returns the closure's return value.
* `thing.update(cx, |thing: &mut T, cx: &mut Context<T>| ...)` allows the closure to mutate the state, and provides a `Context<T>` for interacting with the entity. It returns the closure's return value.
* `thing.update_in(cx, |thing: &mut T, window: &mut Window, cx: &mut Context<T>| ...)` takes a `AsyncWindowContext` or `VisualTestContext`. It's the same as `update` while also providing the `Window`.

Within the closures, the inner `cx` provided to the closure must be used instead of the outer `cx` to avoid issues with multiple borrows.

Trying to update an entity while it's already being updated must be avoided as this will cause a panic.

`WeakEntity<T>` is a weak handle. It has `read_with`, `update`, and `update_in` methods that work the same, but always return an `anyhow::Result` so that they can fail if the entity no longer exists. This can be useful to avoid memory leaks - if entities have mutually recursive handles to each other they will never be dropped.

## Concurrency

All use of entities and UI rendering occurs on a single foreground thread.

`cx.spawn(async move |cx| ...)` runs an async closure on the foreground thread. Within the closure, `cx` is `&mut AsyncApp`.

When the outer cx is a `Context<T>`, the use of `spawn` instead looks like `cx.spawn(async move |this, cx| ...)`, where `this: WeakEntity<T>` and `cx: &mut AsyncApp`.

To do work on other threads, `cx.background_spawn(async move { ... })` is used. Often this background task is awaited on by a foreground task which uses the results to update state.

Both `cx.spawn` and `cx.background_spawn` return a `Task<R>`, which is a future that can be awaited upon. If this task is dropped, then its work is cancelled. To prevent this one of the following must be done:

* Awaiting the task in some other async context.
* Detaching the task via `task.detach()` or `task.detach_and_log_err(cx)`, allowing it to run indefinitely.
* Storing the task in a field, if the work should be halted when the struct is dropped.

A task which doesn't do anything but provide a value can be created with `Task::ready(value)`.

## Elements

The `Render` trait is used to render some state into an element tree that is laid out using flexbox layout. An `Entity<T>` where `T` implements `Render` is sometimes called a "view".

Example:

```
struct TextWithBorder(SharedString);

impl Render for TextWithBorder {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().border_1().child(self.0.clone())
    }
}
```

Since `impl IntoElement for SharedString` exists, it can be used as an argument to `child`. `SharedString` is used to avoid copying strings, and is either an `&'static str` or `Arc<str>`.

UI components that are constructed just to be turned into elements can instead implement the `RenderOnce` trait, which is similar to `Render`, but its `render` method takes ownership of `self` and receives `&mut App` instead of `&mut Context<Self>`. Types that implement this trait can use `#[derive(IntoElement)]` to use them directly as children.

The style methods on elements are similar to those used by Tailwind CSS.

If some attributes or children of an element tree are conditional, `.when(condition, |this| ...)` can be used to run the closure only when `condition` is true. Similarly, `.when_some(option, |this, value| ...)` runs the closure when the `Option` has a value.

## Input events

Input event handlers can be registered on an element via methods like `.on_click(|event, window, cx: &mut App| ...)`.

Often event handlers will want to update the entity that's in the current `Context<T>`. The `cx.listener` method provides this - its use looks like `.on_click(cx.listener(|this: &mut T, event, window, cx: &mut Context<T>| ...)`.

## Actions

Actions are dispatched via user keyboard interaction or in code via `window.dispatch_action(SomeAction.boxed_clone(), cx)` or `focus_handle.dispatch_action(&SomeAction, window, cx)`.

Actions with no data defined with the `actions!(some_namespace, [SomeAction, AnotherAction])` macro call. Otherwise the `Action` derive macro is used. Doc comments on actions are displayed to the user.

Action handlers can be registered on an element via the event handler `.on_action(|action, window, cx| ...)`. Like other event handlers, this is often used with `cx.listener`.

## Notify

When a view's state has changed in a way that may affect its rendering, it should call `cx.notify()`. This will cause the view to be rerendered. It will also cause any observe callbacks registered for the entity with `cx.observe` to be called.

## Entity events

While updating an entity (`cx: Context<T>`), it can emit an event using `cx.emit(event)`. Entities register which events they can emit by declaring `impl EventEmitter<EventType> for EntityType {}`.

Other entities can then register a callback to handle these events by doing `cx.subscribe(other_entity, |this, other_entity, event, cx| ...)`. This will return a `Subscription` which deregisters the callback when dropped.  Typically `cx.subscribe` happens when creating a new entity and the subscriptions are stored in a `_subscriptions: Vec<Subscription>` field.

## Hosted platform seam

- A lane kind's platform is `Platform` (`bongos_hosted_model::platform`); tool-dependent shell snippets come from `RunnerShell` (`generate/shell.rs`) only.
- A variable scope is parsed and matched only through `VariableScope` (`bongos_project_profile_model::scope`).
- A token is found through `TokenSource` (`bongos_hosted_model::tokens`); the Actions token through `bongos_hosted::tokens`.
- A checkout repository comes from `Repository::for_plan` (or `new`, `for_warm`) in `bongos_hosted::checkouts`.
- `script/bongos/hosted-seam-check` enforces this; its token budgets only go down.

# Redaction

- Remove secrets from text only through `bongos_redact::Redactor` (values, patterns, heuristics; a per-caller marker through `with_marker`).
- Never Debug-print a `SecretValue`.
- Redact JSON and TOML through `redact_json` and `redact_toml` (`redact_toml_document` for rendered records).
- `script/bongos/redaction-check` counts the hand-written redaction functions and closures and compares the count with `script/bongos/redaction-budget.txt`.
- The budget only goes down: a pull request that removes one lowers the number in the same pull request, and a new hand-written scrub or redact function needs the redactor instead.

# Errors

- A function that can fail for a reason a caller might act on returns a typed error (a `thiserror` enum in a library crate), never `Result<_, String>`.
- Never decide an outcome by comparing or searching message text: match a variant. Where text crosses a stored or wire boundary, decode it once, beside its encoder.
- Every variant's `Display` text is pinned by a test.
- One error enum per area, each variant carrying the data its message needs, never a preformatted sentence or a `Message(String)` catch-all. The `anyhow` rule below describes the target; `script/bongos/string-errors-check` ratchets the existing uses down.
- Add context with `.context(..)` or `with_context`. Find a typed error you need to match with `downcast_ref` only in-process, never after `format!`, `{e:#}` or the socket.
- `anyhow` is allowed only in the binaries and handlers `bongos`, `bongos_headless`, `bongos_engine_cli` and `bongos_engine_start`; never in `_model` crates or in seam (trait) signatures.
- Anything with a location (a file, a line, a definition) reports it as a `Diagnostic` (`bongos_project_repo_model`, re-exported by `bongos_definitions_check_model`), not a second diagnostic type.
- `script/bongos/string-errors-check` counts `Result<_, String>` types and named message-text matches per crate and compares them with `script/bongos/string-errors.toml`. A count may only go down: run `script/bongos/string-errors-check --write` after lowering one.

# Definition rules

- A crate adds definition rules only through its `contribute(set, context)`, listed as its `RULES` in `CONTRIBUTORS` (`bongos_definitions_check`). Nothing else registers a validator, tree check or hook.
- A rule that needs data takes it from the `RuleContext` or the `DefinitionRuleSet`, never from a `static`. A `static` in a definition-rule module (an interior-mutable one: `Mutex`, `RwLock`, `OnceLock`, `LazyLock`, an atomic) is allowed only when listed in `script/bongos/definition-rules-allow` with a reason, and no rule reads it.
- Extra keys in another crate's file are declared with `extends`; workflow node keys with `node_key`.
- Problems are `Diagnostic`s with structured fields, never text another crate parses (no `split_line`). Do not add `*Problem` or `*Diagnostic` types: `script/bongos/problem-types-ceiling` holds the count, which may only go down.
- Hooks have names; compare them by name, never by `fn_addr_eq`.
- `script/bongos/definition-rules-check` enforces this from `script/bongos/check`; its self-test is `script/bongos/fixtures/definition_rules_check_test.py`.

# Supervision and checks
- A capability the supervision, roll or router code needs from the project or the engine is a method on the port `ProjectPort` or `EnginePort` (`crates/bongos_supervision/src/core/ports.rs`, crate-internal), and one the watcher needs from its host is a method on `HostPort` (`bongos_supervision::watch::host_port`). Do not add a new trait for it.
- Tests use the shared fakes in `bongos_supervision::test_support`, one fake per port (`FakeProject`, `FakeEngine`, `FakeHostPort`), built with their answer and hook builders. When a fake lacks a behavior, extend it; do not write a second impl of the port.
- A notice goes through the `bongos_notify::Notifier` handle, reached by the router through its `NoticeRoute`. Never call `bongos_notify::notify(` directly and never add a `DesktopNotifier`.
- A flaky test is identified by `FlakeId` (check and key) plus `Platform`, both in `bongos_checks_model::flaky`. The registry file `definitions/checks/flaky.toml` names no `platform` for the default platform; a `platform` key in the file is an error. The committed fixtures are in `crates/bongos_checks_model/test-fixtures/`.
- The checks engine has one run queue (`RunTable::waiting`, taken by `RunTable::next_ready` in `bongos_checks`' `run_table.rs`): direct runs and the tries of workflow checks nodes wait in it together, oldest first, and one starts when its task has no live run and the engine is not drained. A new kind of run waits in that queue; never add a second one. Flaky tests are filed through the registry's fix queue (`FlakyQueue`, `bongos_checks::flaky_seams`).
- `script/bongos/check` runs three guards that only ratchet down: `supervision-seams-check` (the port-trait count, `DesktopNotifier` and direct `bongos_notify::notify(` uses, against `supervision-seams-ceilings.toml`), `long-functions-check` (function length in `bongos_checks`, against `long-functions.toml`) and `test-support-check` (leftover hand-written fakes, against `test-support-ceilings.toml`). A count above its ceiling fails; a count below it asks for the ceiling to be lowered. Never raise a ceiling.
- The smoke scenario `script/bongos/scenarios/136-supervision-checks-seams.sh` checks that a flaky test landed by the real app names no platform.
- Self-healing retries count an attempt's end in `count_end` (`bongos_pools::queues`) and sweep exhausted fixes in `hosted_retries` (`bongos_pools::hosted_retries`), both kept apart from the rest of the queue rules; keep them in mind at the next rewrite of the queue rules.

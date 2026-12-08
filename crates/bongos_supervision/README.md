# bongos_supervision

Supervision for bongos: the `supervision` settings, the `heal-tiers` landing check, the
`watchers/` definition folder and the watcher host. Everything here stays behind
`supervision.enabled`; the watcher host refuses to start while it is off.

## Watcher declarations

A declaration is `definitions/watchers/<name>.toml` (see `bongos_supervision_model::watchers`).
The `watchers` definition folder is registered with its validator, which names the file and line
of each problem; files deeper in the folder (scripts) are not declarations.

The nine shipped declarations (`assets/watchers/`) are written to the shipped layer,
`<data dir>/supervision/shipped/<version>/watchers/`. A project declaration with the same name
replaces a shipped one; `enabled = false` (alone, or in a full declaration) turns it off. The
watcher host reads the project's declarations at master's verified commit at the start of every
pass (`git ls-tree` and `git show <commit>:definitions/watchers/...`, the commit from the project's
state store opened for reading only), so a landed change takes effect at the next pass.

## The watcher host

`bongos --watcher-host <project id>` (hidden) runs one host per project on the headless platform.
Its files are under `<project folder>/state/watchers/`:

| File | Written by | What |
| --- | --- | --- |
| `snapshot.json` | the writer | what the writer saw, schema `watch-snapshot 1` |
| `host.lock` | the host | `flock(LOCK_EX \| LOCK_NB)`; a second host exits |
| `host.json` | the host | `{ pid, start_time, last_pass, bongos_version }`, rewritten atomically after every pass |
| `alerts.jsonl` | the host | one alert line per wake, appended with `sync_data` |
| `state/<name>.json` | the host | `{ state, script }` of each watcher, saved atomically after its lines are durable |
| `scratch/<name>/` | the host | a script's private directory, deleted after the pass |

The host logs to `<logs dir>/watcher-host-<project 12 hex>.log`, rotated at
`lanes.host.log_max_bytes`. It never opens the project's store for writing and never writes run
state.

### The snapshot (`watch-snapshot 1`)

One JSON object (`bongos_supervision_model::snapshot::Snapshot`); unknown fields are ignored and a
missing field takes its default:

```json
{
  "schema": "watch-snapshot 1",
  "at": 1800000000000,
  "writer": { "pid": 100, "start_time": 5, "mode": "window", "gone": false },
  "live": true,
  "handover": { "to_pid": 200, "to_alive": true, "since": 1800000000000 },
  "runs": [ { "id": "", "workflow": "", "lane": "", "lifecycle": "running", "attention": "none",
              "test_mode": false, "failure": { "class": "", "reason": "", "key": "" },
              "failed_at": null, "attention_since": null,
              "nodes": [ { "key": "", "try": 1, "pid": 0, "start_time": 0,
                           "last_output_at": 0, "waiting": "none", "process_gone": false } ] } ],
  "lanes": [ { "id": "", "kind": "", "state": "running", "halt_reason": null, "halted_at": null,
               "host_pid": null, "host_gone": false, "recorded_live": false,
               "stopped_by_request": false } ],
  "queues_exhausted": [ { "queue": "", "item": "", "at": 0 } ],
  "waits": [ { "run": "", "reason": "environment", "since": 0, "long": false } ],
  "checks_waiting": [ { "task": "", "check": "", "pool": "", "since": 0 } ],
  "locations": [ { "name": "", "path": "", "floor": null } ],
  "drives": [ { "name": "", "mount": "" } ],
  "stop_requested": false,
  "last_job": null,
  "owners": [ { "task": "", "lane": "", "state": "halted", "since": 0 } ],
  "area_waits": [ { "task": "", "tag": "", "with": "", "where_": "" } ],
  "holds": [ { "pool": "", "holder": "", "level": "job", "since": 0, "waiters": [] } ],
  "holds_too_long": [ { "pool": "", "holder": "", "held": 0 } ],
  "estimates": [ { "run": "", "estimate": 0, "margin": 0, "source": { "history": { "n": 12 } },
                   "at": 0 } ]
}
```

The last five fields serve `stuck-holder`: an `owners` entry is a task's owner record (`state`
is `active`, `halted` or `stopped`), `area_waits` says which task waits for an area tag another
holds, `holds` are the pool holds with their waiters (`level` is `node`, `job` or `run`),
`holds_too_long` the holds past their `max_hold` (`held`, in milliseconds), and `estimates` the
`supervision/estimate/<run id>` rows (`source` is `{ "history": { "n": <jobs> } }` or
`"fallback"`; `estimate` and `margin` are milliseconds). `attention_since` on a run is the time of
the event that raised its attention.

Times are Unix milliseconds. The host decides `writer.gone` itself (the writer's pid and start
time) and reads free space and mounts live; the other fields are the writer's. With a `live`
snapshot whose writer is gone, only `dead-process`, `low-disk` and `missing-drive` run.

### Alert lines (`watch-alert 1`)

`alerts.jsonl` holds one JSON object per line:

```json
{ "schema": "watch-alert 1", "seq": 12, "at": 1800000000000, "watcher": "halt", "kind": "alert",
  "key": "task:tests-failed:test", "target": { "run": "run-1" }, "severity": "alert",
  "to": "healer", "text": "build halted: the tests failed", "late": false, "again": false }
```

`seq` counts up per project, continuing from the log's last line when a host starts. `target` is
`"project"`, `{ "run": id }`, `{ "lane": id }` or `{ "location": name }`. `again` marks a wake of a
key that already woke within `watch.repeat_minutes`; `late` marks a halt found after a gap. A line
appended before a crash that came before its watcher's state was saved is replayed into that
state when the host starts again, so the repeat is marked `again` and no line is lost.

A watcher that fails, times out, returns an invalid result or panics is skipped for the pass, its
state unchanged, with one line `watcher <name> failed: <reason>` (key `watcher:<name>`, target
`"project"`, to the person).

While no writer is live (nobody routes the alerts) each new person alert that is not `again` is
sent once as a desktop notification.

### Scripts

A `program` declaration's script runs through the workflow program runner with no commands, no
network, no MCP and nothing writable but its private scratch directory; with no OS sandbox it is
refused ("refused: no OS sandbox"), since nobody can consent for a watcher. The document at
`$BONGOS_STATE` carries `inputs = { snapshot, state, now, thresholds }` (the snapshot filtered by
the declaration's `only`, the script's state from its last pass, the time in Unix milliseconds,
the declaration's `[thresholds]`). The script writes `$BONGOS_RESULT`:

```json
{ "lines": [ { "kind": "alert", "key": "release:late", "target": "project", "text": "..." } ],
  "state": { } }
```

checked strictly (no other field anywhere; `kind` is `report` or `alert`; `key` is not empty).
Its lines go to the declaration's `to` (the person by default). `watch.script_seconds` bounds a
run.

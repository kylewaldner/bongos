//! The shared table of redaction cases, gathered from the tests of every redaction mechanism.
//! A row names the text a redactor is given, what it is told to hide (secret values or
//! patterns; nothing for the token-shape heuristics), the strings that must not survive and the
//! ordinary strings that must. Rows are named after the test file they came from.

/// What a redactor is told to hide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The exact secret values a job holds.
    Values,
    /// The user's secret regex patterns.
    Patterns,
    /// Nothing: the redactor finds token-shaped text by itself.
    Heuristics,
}

#[derive(Clone, Copy, Debug)]
pub struct Case {
    pub name: &'static str,
    pub kind: Kind,
    pub text: &'static str,
    pub values: &'static [&'static str],
    pub patterns: &'static [&'static str],
    /// Strings that must not survive in the output.
    pub hidden: &'static [&'static str],
    /// Ordinary strings that must stay.
    pub kept: &'static [&'static str],
}

type Strs = &'static [&'static str];

const fn v(name: &'static str, text: &'static str, values: Strs, hidden: Strs, kept: Strs) -> Case {
    Case {
        name,
        kind: Kind::Values,
        text,
        values,
        patterns: &[],
        hidden,
        kept,
    }
}

const fn p(
    name: &'static str,
    text: &'static str,
    patterns: Strs,
    hidden: Strs,
    kept: Strs,
) -> Case {
    Case {
        name,
        kind: Kind::Patterns,
        text,
        values: &[],
        patterns,
        hidden,
        kept,
    }
}

const fn h(name: &'static str, text: &'static str, hidden: Strs, kept: Strs) -> Case {
    Case {
        name,
        kind: Kind::Heuristics,
        text,
        values: &[],
        patterns: &[],
        hidden,
        kept,
    }
}

/// The secret patterns of the snapshot tests: shapes no secret scanner knows.
pub const SNAPSHOT_PATTERNS: Strs = &[
    "SECRET-[0-9]{6}",
    "tok_[a-z]{8}",
    "[0-9]{6}-TAIL",
    "ключ-[а-я]{4}",
];

const ESCAPED: &str = "K9q\"Zx\\Vb\nWm\tJr";
const ESCAPED_PARTS: Strs = &["K9q", "Zx", "Vb", "Wm", "Jr"];
const DOCS_TOKEN: &str = "tok-5d0c4a-documents-secret";
const CACHE_TOKEN: &str = "s3cr3t-repository-token-value";

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    // crates/bongos_hosted/src/scrub_tests.rs
    v("scrub-plan-tokens", "auth ghp_app123 then ghp_wake456", &["ghp_app123", "ghp_wake456"], &["ghp_app123", "ghp_wake456"], &["auth ", " then "]),
    v("scrub-unknown-value-stays", "ghp_other here", &[], &[], &["ghp_other here"]),
    v("scrub-job-token", "job ghs_job789 api ghs_api456", &["ghs_job789", "ghs_api456"], &["ghs_job789", "ghs_api456"], &["job ", " api "]),
    v("scrub-names-without-host", "owner/project owner/app ghp_x", &["ghp_x"], &["ghp_x"], &["owner/project owner/app "]),
    v("scrub-line-without-secret", "timer environment: done; the lane workflow was written", &["ghp_app123"], &[], &["timer environment: done; the lane workflow was written"]),
    v("scrub-secret-names-stay", "APP_TOKEN=ghp_app123; secrets to add (names only): WAKE_TOKEN, APP_READ_TOKEN", &["ghp_app123"], &["ghp_app123"], &["APP_TOKEN=", "WAKE_TOKEN, APP_READ_TOKEN"]),
    v("scrub-no-plan", "owner/app ghp_app123 ghp_p https://example.com/owner/project.git", &[], &[], &["owner/app ghp_app123 ghp_p"]),
    v("scrub-alert-token", "ghp_app123 github_pat_alerts789 ghp_other ALERTS_TOKEN", &["ghp_app123", "github_pat_alerts789"], &["ghp_app123", "alerts789"], &["ghp_other ALERTS_TOKEN"]),
    v("scrub-empty-alert-token", "a b", &[], &[], &["a b"]),
    v("scrub-repositories-stay", "pushed owner/project and owner/app; cloned https://example.com/owner/app.git and git@example.com:owner/project.git; workflows on owner/actions-host", &[], &[], &["owner/actions-host"]),
    v("scrub-alert-repositories-stay", "owner/project, owner/app, owner/actions-host; issues on owner/alerts", &[], &[], &["issues on owner/alerts"]),
    v("scrub-commit-id-stays", "landed 0123456789abcdef0123456789abcdef01234567 with ghp_app123", &["ghp_app123"], &["ghp_app123"], &["0123456789abcdef0123456789abcdef01234567"]),
    // crates/bongos_hosted/src/evidence_tests.rs
    v("evidence-every-field", "use hunter2 to log in; node-hunter2; token = \"hunter2\"\nother = 'hunter2'\n; {\"kind\":\"log\",\"text\":\"saw hunter2\"}", &["hunter2", "other-secret"], &["hunter2"], &["use ", " to log in", "node-", "token = \"", "other = '", "\"text\":\"saw "]),
    v("evidence-escaped-secret", "before K9q\"Zx\\Vb\nWm\tJr after", &[ESCAPED], ESCAPED_PARTS, &["before ", " after"]),
    v("evidence-escaped-secret-toml-form", "token = \"K9q\\\"Zx\\\\Vb\\nWm\\tJr\"\n", &[ESCAPED], ESCAPED_PARTS, &["token = \""]),
    v("evidence-escaped-secret-json-form", r#"{"kind":"log","text":"K9q\"Zx\\Vb\nWm\tJr"}"#, &[ESCAPED], ESCAPED_PARTS, &[r#"{"kind":"log","text":""#]),
    v("evidence-longer-secrets-win", "abcdef abc secret", &["abc", "abcdef", "secret"], &["abc"], &[]),
    v("evidence-overlapping-secrets", "abcdef xabcdefx ab bcdef", &["ab", "bcdef"], &["ab", "bcdef", "cde"], &[" x"]),
    v("evidence-repository-never-hides-secret", "alphatoken", &["hatoken"], &["hatoken", "token"], &["alp"]),
    v("evidence-host-never-shields-secret", "app-workflows-tok; app-workflows runs", &["workflows-tok"], &["workflows-tok"], &["app-", "app-workflows runs"]),
    v("evidence-cut-secret", "QWERTYUIOPASDFGHJKL QWERTYUIOPASDFGHJKL QWERTYUIOPASDFGHJKL ", &["QWERTYUIOPASDFGHJKL"], &["QW", "KL"], &[]),
    v("evidence-truncated-name", "task", &["task"], &["task"], &[]),
    v("evidence-empty-secret", "id = \"run-7\"\nstarted_by = \"lane\"\n", &[""], &[], &["id = \"run-7\"\nstarted_by = \"lane\"\n"]),
    v("evidence-secret-inside-word", "xhunter2y", &["hunter2"], &["hunter2"], &["x", "y"]),
    v("evidence-without-host", "port alpha to beta with hunter2", &["hunter2"], &["hunter2"], &["port alpha to beta with "]),
    v("evidence-repositories-stay", "run-7 ship build the thing task failed; port alpha to beta from workflows; apply app to happy; acme owns it", &[], &[], &["apply app to happy"]),
    v("evidence-project-forms-stay", "acme/site site app acme/app-service https://github.com/acme/site.git hunter2", &["hunter2"], &["hunter2"], &["acme/site site app acme/app-service https://github.com/acme/site.git "]),
    // The `<redacted>` token copies: crates/bongos_hosted/src/documents_view_tests.rs,
    // crates/bongos_hosted/src/cache_toolchain_tests.rs, crates/bongos_hosted_setup/src/git_writes_tests.rs
    v("token-documents-fetch", "fatal: '/base/gone-tok-5d0c4a-documents-secret.git' does not appear to be a git repository", &[DOCS_TOKEN], &[DOCS_TOKEN, "5d0c4a"], &["fatal: '/base/gone-", ".git' does not appear"]),
    v("token-documents-project-url", "fatal: '/base/acme-private-plans.git' does not appear to be a git repository; tok-5d0c4a-documents-secret (HOSTED_PROJECT_TOKEN)", &[DOCS_TOKEN], &[DOCS_TOKEN], &["acme-private-plans", "HOSTED_PROJECT_TOKEN"]),
    v("token-cache-toolchain-clone", "the warm clone was not prepared: app: fatal: '/base/missing-s3cr3t-repository-token-value.git' does not appear to be a git repository", &[CACHE_TOKEN], &[CACHE_TOKEN, "s3cr3t"], &["the warm clone was not prepared: app: ", "/base/missing-"]),
    v("token-cache-toolchain-command", "ToolCommand { program: \"rustc\", args: [\"--version\"], env: [(\"PATH\", \"/usr/bin\"), (\"HOME\", \"/home/u\")] }", &[CACHE_TOKEN, "actions-token-value"], &[], &["ToolCommand { program: \"rustc\", args: [\"--version\"], env: [(\"PATH\", \"/usr/bin\"), (\"HOME\", \"/home/u\")] }"]),
    v("token-git-writes-clone", "git clone: fatal: repository '/base/remotes/missing-bongos_hosted_setup/o/r.git' does not exist", &["bongos_hosted_setup"], &["bongos_hosted_setup"], &["git clone: ", "/o/r.git"]),
    // crates/bongos_pools_model/src/item_scrub_tests.rs
    v("item-scrub-field", "see sk-abc now", &["sk-abc"], &["sk-abc"], &["see ", " now"]),
    v("item-scrub-plain-field", "repo acme/widgets", &[], &[], &["repo acme/widgets"]),
    v("item-scrub-area", "sk-area", &["sk-area"], &["sk-area"], &[]),
    v("item-scrub-path", "src/sk-file.rs", &["sk-file"], &["sk-file"], &["src/", ".rs"]),
    v("item-scrub-scope-note", "no sk-why", &["sk-why"], &["sk-why"], &["no "]),
    v("item-scrub-derived-note", "sk-t a sk-b", &["sk-t", "sk-b"], &["sk-t", "sk-b"], &[" a "]),
    v("item-scrub-entries-alike", "sk-a sk-b ui sk-x sk-y", &["sk-a", "sk-b", "sk-x", "sk-y"], &["sk-a", "sk-b", "sk-x", "sk-y"], &["ui"]),
    v("item-scrub-nothing", "b ui src/x.rs", &[], &[], &["b ui src/x.rs"]),
    // crates/bongos_project_repo/src/snapshot_tests.rs
    p("snapshot-history", "keys SECRET-111111 and SECRET-222222, then SECRET-333333-TAIL and ключ-абвг 日本", SNAPSHOT_PATTERNS, &["SECRET-111111", "SECRET-222222", "SECRET-333333", "333333-TAIL", "ключ-абвг"], &["keys ", " and ", ", then ", " 日本"]),
    p("snapshot-todo-id", "todo-tok_abcdefgh", SNAPSHOT_PATTERNS, &["tok_abcdefgh"], &["todo-"]),
    p("snapshot-branch", "feature/tok_qwertyui", SNAPSHOT_PATTERNS, &["tok_qwertyui"], &["feature/"]),
    p("snapshot-task-id", "SECRET-999999", SNAPSHOT_PATTERNS, &["SECRET-999999"], &[]),
    p("snapshot-exported-file", "token = \"plain\"\n[linear]\ntoken = \"abc\"\n[map]\n\"SECRET-555555\" = 1\nnote = \"tok_zzzzzzzz\"\n", SNAPSHOT_PATTERNS, &["SECRET-555555", "tok_zzzzzzzz"], &["token = \"plain\"", "[map]"]),
    p("snapshot-exported-path", "linear/SECRET-777777/notes.txt", SNAPSHOT_PATTERNS, &["SECRET-777777"], &["linear/", "/notes.txt"]),
    p("snapshot-exported-log", "line one\nSECRET-888888 on line two\n", SNAPSHOT_PATTERNS, &["SECRET-888888"], &["line one\n", " on line two"]),
    p("snapshot-exporter-error", "the exporter broke on SECRET-424242", SNAPSHOT_PATTERNS, &["SECRET-424242"], &["the exporter broke on "]),
    p("snapshot-invalid-pattern-branch", "SECRET-123123", SNAPSHOT_PATTERNS, &["SECRET-123123"], &[]),
    p("snapshot-overlapping-matches", "a SECRET-123456-TAIL b", SNAPSHOT_PATTERNS, &["SECRET-123456", "123456-TAIL"], &["a ", " b"]),
    p("snapshot-repeated-matches", "SECRET-000001SECRET-000002", SNAPSHOT_PATTERNS, &["SECRET-000001", "SECRET-000002"], &[]),
    p("snapshot-two-matches", "x tok_abcdefgh y tok_hgfedcba z", SNAPSHOT_PATTERNS, &["tok_abcdefgh", "tok_hgfedcba"], &["x ", " y ", " z"]),
    p("snapshot-unicode", "ключ-абвг→ok", SNAPSHOT_PATTERNS, &["ключ-абвг"], &["→ok"]),
    p("snapshot-nothing-matches", "nothing here, 日本; started the backfill", SNAPSHOT_PATTERNS, &[], &["nothing here, 日本; started the backfill"]),
    p("snapshot-no-patterns", "SECRET-123456 stays", &[], &[], &["SECRET-123456 stays"]),
    // crates/bongos_notify_model/src/notification_tests.rs (the body of a notification)
    h("notification-normal-sentence", "Build finished in 3 minutes: 12 passed, 0 failed (main).", &[], &["Build finished in 3 minutes: 12 passed, 0 failed (main)."]),
    h("notification-before-truncation", "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx ghp_abcdefghijklmnopqrstuvwxyz", &["ghp_", "abcdefghijklmnopqrstuvwxyz"], &["xxxxxxxxxx"]),
    h("notification-secret-prefixes", "used ghp_abc123 gho_abc123 github_pat_abc123 glpat-abc123 sk-abc123 xoxb-abc123 xoxp-abc123 AKIAabc123 today", &["abc123", "ghp_", "gho_", "github_pat_", "glpat-", "sk-", "xox", "AKIA"], &["used ", " today"]),
    h("notification-prefix-inside-word", "a task-force and risk-free", &[], &["a task-force and risk-free"]),
    h("notification-bearer", "Authorization: Bearer abc.def done", &["Bearer", "abc.def"], &["Authorization: ", " done"]),
    h("notification-bearer-any-case", "bearer xyz BEARER uvw", &["bearer", "xyz", "BEARER", "uvw"], &[]),
    h("notification-bearer-alone", "a Bearer", &[], &["a Bearer"]),
    h("notification-assignments", "set TOKEN=hunter2 SECRET=hunter2 PASSWORD=hunter2 PASSWD=hunter2 now", &["hunter2"], &["set TOKEN=", "PASSWD=", " now"]),
    h("notification-assignment-names", "set KEY=hunter2 api_key=hunter2 My_Token_2=hunter2 now", &["hunter2"], &["set KEY=", "My_Token_2=", " now"]),
    h("notification-plain-assignments", "PATH=/usr/bin ok a=b a=1&b=2", &[], &["PATH=/usr/bin ok a=b a=1&b=2"]),
    h("notification-assignments-in-urls", "url?access_token=abc123 a=1&api_key=hunter2&b=2 \"API_KEY=hunter2\" 'SECRET=x'", &["abc123", "hunter2", "=x"], &["url?access_token=", "a=1&api_key=", "&b=2", "\"API_KEY=", "'SECRET="]),
    h("notification-assignments-in-lists", "FOO=1,PASSWORD=x --api-key=x A=1;TOKEN=x;B=2", &["x"], &["FOO=1,PASSWORD=", "--api-key=", "A=1;TOKEN=", ";B=2"]),
    h("notification-invisible-in-names", "gh\u{200B}p_abc123 API\u{2060}_KEY=x", &["abc123", "\u{200B}", "\u{2060}", "=x"], &["API_KEY="]),
    h("notification-invisible-dropped", "a\u{200B}\u{200F}\u{202A}\u{202E}\u{2060}\u{2064}\u{2066}\u{2069}\u{FEFF}\u{2028}\u{2029}\u{00AD}\u{061C}\u{180E}b", &["\u{200B}", "\u{202E}", "\u{2028}", "\u{FEFF}", "\u{180E}"], &["ab"]),
    h("notification-default-ignorables", "a\u{034F}\u{180B}\u{180C}\u{180D}\u{180F}\u{17B4}\u{17B5}\u{2065}\u{1BCA0}\u{1BCA3}b gh\u{034F}p_abc123 gh\u{1BCA3}p_abc123", &["\u{034F}", "\u{1BCA0}", "\u{1BCA3}", "abc123"], &["ab"]),
    h("notification-invisible-cannot-split", "gh\u{FE0F}p_abc123 ghp\u{E0041}_abc123 ghp\u{3164}_abc123 ghp\u{E0100}_abc123", &["abc123", "\u{FE0F}", "\u{E0041}", "\u{3164}", "\u{E0100}"], &[]),
    h("notification-control-characters", "a\u{7}b\u{1b}[0mc\u{0}d a\tb", &["\u{7}", "\u{1b}", "\u{0}", "\t"], &["ab[0mcd", "a b"]),
    h("notification-control-before-blank-line", "\u{1b}\nreal", &["\u{1b}"], &["real"]),
    h("notification-only-control-characters", "\u{7}\u{0}", &["\u{7}", "\u{0}"], &[]),
    h("notification-long-runs", "hash 0123456789abcdef0123456789abcdef ok blob Ab+/Ab+/Ab+/Ab+/Ab+/Ab+/Ab+/Ab+/Ab+/Ab+/==", &["0123456789abcdef", "Ab+/"], &["hash ", " ok blob "]),
    h("notification-short-run", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", &[], &["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]),
    h("notification-quoted-values", "API_KEY=\"hunter2\" --password='x' TOKEN=`x`", &["hunter2", "'x'", "`x`", "\""], &["API_KEY=", "--password=", "TOKEN="]),
    h("notification-unclosed-quote", "TOKEN=\"abc def", &["abc", "def", "\""], &["TOKEN="]),
    h("notification-quoted-then-assignment", "TOKEN=\"é\"&a=b", &["é", "\""], &["TOKEN=", "&a=b"]),
    h("notification-empty-value", "TOKEN=", &[], &["TOKEN="]),
    h("notification-quoted-values-with-spaces", "set API_KEY=\"hunter two three\" now --password='correct horse battery' ok", &["hunter", "two", "three", "correct", "horse", "battery"], &["set API_KEY=", " now --password=", " ok"]),
    h("notification-escaped-quote", r#"TOKEN="ab\"cd ef" after"#, &["ab", "cd ef"], &["TOKEN=", " after"]),
    h("notification-glued-text", r#"TOKEN="abc"leak more"#, &["abc", "leak"], &["TOKEN=", " more"]),
    h("notification-glued-escape", r#"TOKEN='a'b\'c,x=1"#, &["'a'", "b\\'c"], &["TOKEN=", ",x=1"]),
    h("notification-value-delimiters", "token=abc&x=1 token=abc,x token=abc;x", &["abc"], &["token=", "&x=1", ",x", ";x"]),
    h("notification-odd-bearer", "Bearer", &[], &["Bearer"]),
    h("notification-odd-prefix", "ghp_", &["ghp_"], &[]),
    h("notification-odd-assignments", "KEY= =KEY == % -=- ////", &[], &["KEY=", " =KEY == % -=- ////"]),
    h("notification-odd-characters", "\u{1f600} e\u{301}", &[], &["\u{1f600} e\u{301}"]),
];

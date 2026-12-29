use super::*;

/// A YAML scalar: plain when it is safe, else single-quoted.
pub(super) fn scalar(value: &str) -> String {
    let plain = !value.is_empty()
        && !value.starts_with(['-', '.'])
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/'));
    if plain {
        value.to_string()
    } else {
        quoted(value)
    }
}

/// A single-quoted YAML scalar.
pub(super) fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// A single-quoted shell word.
pub(super) fn shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

pub(super) fn secret(name: &str) -> String {
    format!("${{{{ secrets.{name} }}}}")
}

#[derive(Default)]
pub(super) struct Step {
    pub(super) name: String,
    pub(super) id: Option<String>,
    pub(super) condition: Option<String>,
    /// Written as `continue-on-error: true` when set.
    pub(super) continue_on_error: bool,
    pub(super) timeout_minutes: Option<u32>,
    pub(super) uses: Option<String>,
    pub(super) env: Vec<(String, String)>,
    pub(super) with: Vec<(String, String)>,
    pub(super) run: Option<String>,
}

impl Step {
    pub(super) fn run(name: &str, script: String) -> Self {
        Self {
            name: name.into(),
            run: Some(script),
            ..Self::default()
        }
    }

    pub(super) fn id(mut self, id: &str) -> Self {
        self.id = Some(id.into());
        self
    }

    pub(super) fn condition(mut self, condition: &str) -> Self {
        self.condition = Some(condition.into());
        self
    }

    pub(super) fn env(mut self, name: &str, value: String) -> Self {
        self.env.push((name.into(), value));
        self
    }

    pub(super) fn render(&self, out: &mut String) {
        let _ = writeln!(out, "      - name: {}", scalar(&self.name));
        if let Some(id) = &self.id {
            let _ = writeln!(out, "        id: {id}");
        }
        if let Some(condition) = &self.condition {
            let _ = writeln!(out, "        if: {condition}");
        }
        if self.continue_on_error {
            out.push_str("        continue-on-error: true\n");
        }
        if let Some(minutes) = self.timeout_minutes {
            let _ = writeln!(out, "        timeout-minutes: {minutes}");
        }
        if let Some(uses) = &self.uses {
            let _ = writeln!(out, "        uses: {uses}");
        }
        for (key, entries) in [("env", &self.env), ("with", &self.with)] {
            if entries.is_empty() {
                continue;
            }
            let _ = writeln!(out, "        {key}:");
            for (name, value) in entries {
                if value.contains('\n') {
                    let _ = writeln!(out, "          {name}: |");
                    for line in value.lines() {
                        let _ = writeln!(out, "            {line}");
                    }
                } else {
                    let _ = writeln!(out, "          {name}: {value}");
                }
            }
        }
        if let Some(script) = &self.run {
            let _ = writeln!(out, "        run: |");
            for line in script.lines() {
                if line.is_empty() {
                    out.push('\n');
                } else {
                    let _ = writeln!(out, "          {line}");
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Job {
    pub(super) name: &'static str,
    /// The job's key when it is not `name`.
    pub(super) key: Option<String>,
    /// The job's own `concurrency:` block, as written beneath it.
    pub(super) concurrency: Option<String>,
    /// The job's `name:`, the name its runs show.
    pub(super) title: Option<String>,
    pub(super) condition: Option<String>,
    pub(super) runs_on: String,
    /// The job's `strategy:` block, as written beneath it.
    pub(super) strategy: Option<String>,
    pub(super) environment: Option<&'static str>,
    pub(super) timeout_minutes: Option<u32>,
    pub(super) env: Vec<(String, String)>,
    pub(super) steps: Vec<Step>,
}

impl Job {
    pub(super) fn render(&self, out: &mut String) {
        out.push_str("jobs:\n");
        self.render_job(out);
    }

    /// The job under a `jobs:` key written by the caller.
    pub(super) fn render_job(&self, out: &mut String) {
        match &self.key {
            Some(key) => {
                let _ = writeln!(out, "  {key}:");
            }
            None => {
                let _ = writeln!(out, "  {}:", self.name);
            }
        }
        if let Some(title) = &self.title {
            let _ = writeln!(out, "    name: {}", scalar(title));
        }
        if let Some(condition) = &self.condition {
            let _ = writeln!(out, "    if: {condition}");
        }
        let _ = writeln!(out, "    runs-on: {}", scalar(&self.runs_on));
        if let Some(concurrency) = &self.concurrency {
            out.push_str("    concurrency:\n");
            out.push_str(concurrency);
        }
        if let Some(strategy) = &self.strategy {
            out.push_str("    strategy:\n");
            out.push_str(strategy);
        }
        if let Some(environment) = self.environment {
            let _ = writeln!(out, "    environment: {environment}");
        }
        if let Some(minutes) = self.timeout_minutes {
            let _ = writeln!(out, "    timeout-minutes: {minutes}");
        }
        if !self.env.is_empty() {
            out.push_str("    env:\n");
            for (name, value) in &self.env {
                let _ = writeln!(out, "      {name}: {value}");
            }
        }
        out.push_str("    steps:\n");
        for step in &self.steps {
            step.render(out);
        }
    }
}

/// `permissions` holding only what `tokens.actions` needs: `actions: write` when the engine uses
/// the job's own token for the Actions API, else nothing (every other credential is a secret).
pub(super) fn permissions(plan: &HostedPlan) -> &'static str {
    if plan.tokens.actions_uses_job_token() {
        "permissions:\n  actions: write\n"
    } else {
        "permissions: {}\n"
    }
}

pub(super) const DEFAULTS: &str = "defaults:\n  run:\n    shell: bash\n";

pub(super) fn concurrency(group: &str) -> String {
    format!("concurrency:\n  group: {group}\n  cancel-in-progress: false\n")
}

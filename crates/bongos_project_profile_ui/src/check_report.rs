//! The one definitions check both `project: check definitions` and `project profile: validate`
//! show: the check of a checkout on disk, and the text and rows of its report.

use std::path::{Path, PathBuf};

use bongos_definitions_check::{MachineFacts, check, load_checkout};
use bongos_definitions_check_model::{Group, Report, render_text};
use bongos_project_repo::CheckSettings;
use bongos_project_repo_model::checks::SizeLimits;

/// The report of the check of `checkout` (the folder holding `definitions/`) with the shipped
/// settings and `facts`. Reads the checkout and nothing else; blocks, so call it off the main
/// thread. The error is the reason the checkout cannot be checked at all.
pub fn check_report(checkout: &Path, facts: &MachineFacts) -> Result<Report, String> {
    let settings = CheckSettings::shipped();
    let defaults = SizeLimits::default();
    let limits = SizeLimits {
        text_file_limit_bytes: settings.u64_at(
            "project_repository.text_file_limit_bytes",
            defaults.text_file_limit_bytes,
        ),
        image_limit_bytes: settings.u64_at(
            "project_repository.image_limit_bytes",
            defaults.image_limit_bytes,
        ),
    };
    let (files, load_problems) = load_checkout(checkout, &limits)
        .map_err(|error| format!("{}: {error}", checkout.display()))?;
    let checked = check(&files, facts, &settings);
    let mut problems = load_problems;
    problems.extend(checked.problems);
    Ok(Report::new(
        checkout.to_string_lossy(),
        problems,
        checked.machine_checks_ran,
        checked.machine_checks_not_run,
        checked.not_checked,
    ))
}

/// The text of `report` and, for each problem line, its (0-based row in the text, absolute file,
/// 1-based line). A problem with no line opens line 1; problem files are relative to `checkout`.
pub fn report_view(report: &Report, checkout: &Path) -> (String, Vec<(u32, PathBuf, usize)>) {
    let text = render_text(report);
    let lines: Vec<&str> = text.lines().collect();
    let mut rows = Vec::new();
    let mut cursor = 0;
    for group in [Group::Definitions, Group::Machine, Group::HostedOffline] {
        for problem in report.problems.iter().filter(|p| p.group == group) {
            let expected = match problem.line {
                Some(line) => format!(
                    "{}:{}: {}: {}",
                    problem.file, line, problem.rule, problem.message
                ),
                None => format!("{}: {}: {}", problem.file, problem.rule, problem.message),
            };
            let Some(offset) = lines[cursor..].iter().position(|line| *line == expected) else {
                continue;
            };
            let row = cursor + offset;
            cursor = row + 1;
            let line = problem.line.map_or(1, |line| line as usize);
            rows.push((row as u32, checkout.join(&problem.file), line));
        }
    }
    (text, rows)
}

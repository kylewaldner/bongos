//! Tests of the definition helpers over a temporary directory: layers, materializing, validating
//! and creating a definition. Nothing here touches the real home.

use std::fs;
use std::path::Path;

use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{Ceilings, Layer, LayerDirs, Resolved, Severity, ValidationContext};
use tempfile::TempDir;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::{DefinitionSource, FsSource, MachineContext, RETIRED_AGENT_TEXT};

use crate::definitions::{
    DEFAULT_NAME, DefinitionError, ShippedFile, definition_path, materialize, new_definition,
    next_free_name, profile_dir, profile_layer_dir, project_layer_dir, shipped_dir,
    validate_definitions, validate_definitions_from, validate_definitions_in,
    validate_project_definitions_judging,
};

/// A definition whose only node routes to a node that does not exist, so validate reports an
/// error on the line of the route.
const BROKEN: &str = "schema = 1\n\
name = \"broken\"\n\
start = \"only\"\n\
\n\
[nodes.only]\n\
kind = \"program\"\n\
use = \"wait\"\n\
routes = [{ to = \"nowhere\" }]\n\
\n\
[ends.done]\n\
kind = \"success\"\n";

fn write_definition(layer: &Path, dir: &str, text: &str) {
    let dir = layer.join(dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(DEFINITION_FILE), text).unwrap();
}

fn profile_only(dir: &Path) -> LayerDirs {
    LayerDirs {
        profile: Some(dir.to_path_buf()),
        ..LayerDirs::default()
    }
}

#[test]
fn layer_directories_follow_the_layout() {
    assert_eq!(
        shipped_dir(Path::new("/data"), "1.2.3"),
        Path::new("/data/workflows/shipped/1.2.3")
    );
    assert_eq!(
        profile_dir(Path::new("/home/a")),
        Path::new("/home/a/.bongos/workflows")
    );
    assert_eq!(
        project_layer_dir(Path::new("/home/a/.bongos"), "web"),
        Path::new("/home/a/.bongos/projects/web/workflows")
    );
}

#[test]
fn an_empty_shipped_set_creates_nothing() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("shipped").join("1.0.0");
    assert_eq!(materialize(&dir, &[]).unwrap(), 0);
    assert!(!dir.exists(), "not even the directory");
}

#[test]
fn materializing_writes_missing_files_and_never_overwrites() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("shipped");
    let files = [
        ShippedFile {
            path: "a/workflow.toml",
            contents: "one",
        },
        ShippedFile {
            path: "a/prompt.md",
            contents: "two",
        },
    ];
    assert_eq!(materialize(&dir, &files).unwrap(), 2);
    fs::write(dir.join("a/prompt.md"), "edited").unwrap();
    fs::remove_file(dir.join("a/workflow.toml")).unwrap();
    assert_eq!(
        materialize(&dir, &files).unwrap(),
        1,
        "only the missing file"
    );
    assert_eq!(
        fs::read_to_string(dir.join("a/workflow.toml")).unwrap(),
        "one"
    );
    assert_eq!(
        fs::read_to_string(dir.join("a/prompt.md")).unwrap(),
        "edited"
    );

    let escape = [ShippedFile {
        path: "../outside",
        contents: "x",
    }];
    assert!(materialize(&dir, &escape).is_err());
    assert!(!temp.path().join("outside").exists());
}

#[test]
fn validate_lists_the_errors_of_a_fixture_with_node_and_line() {
    let temp = TempDir::new().unwrap();
    write_definition(temp.path(), "broken", BROKEN);
    let report = validate_definitions(
        &profile_only(temp.path()),
        None,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();

    assert_eq!(report.definitions.len(), 1);
    let definition = &report.definitions[0];
    assert_eq!(definition.name, "broken");
    assert_eq!(definition.layer, Layer::Profile);
    assert!(definition.load_error.is_none());
    let line = BROKEN
        .lines()
        .position(|line| line.contains("nowhere"))
        .unwrap()
        + 1;
    let found = definition
        .diagnostics
        .iter()
        .find(|diagnostic| {
            diagnostic.severity == Severity::Error && diagnostic.message.contains("nowhere")
        })
        .unwrap_or_else(|| {
            panic!(
                "an error names the missing node: {:?}",
                definition.diagnostics
            )
        });
    assert_eq!(found.node.as_deref(), Some("only"));
    assert_eq!(found.line, line);

    let text = report.render();
    assert!(
        text.contains(&format!("error: [only] line {line}: ")),
        "{text}"
    );
    assert!(text.contains("broken (profile)"), "{text}");
    assert!(report.error_count() >= 1);
}

#[test]
fn validate_reports_a_file_that_does_not_parse_and_duplicate_names() {
    let temp = TempDir::new().unwrap();
    write_definition(
        temp.path(),
        "bad",
        "schema = 1\nname = \"bad\"\nstart = [\n",
    );
    write_definition(temp.path(), "one", BROKEN);
    write_definition(temp.path(), "two", BROKEN);
    let report = validate_definitions(
        &profile_only(temp.path()),
        None,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let text = report.render();
    assert!(
        report
            .resolution_errors
            .iter()
            .any(|error| error.contains("duplicate name in profile")),
        "{text}"
    );
    // A file that does not parse has no name to resolve by, so it is a problem of its layer.
    assert!(
        report
            .resolution_errors
            .iter()
            .any(|error| error.contains("bad") && error.contains("(profile)")),
        "{text}"
    );
    assert!(report.error_count() >= 2, "{text}");
}

#[test]
fn validate_one_by_name_and_unknown_names() {
    let temp = TempDir::new().unwrap();
    write_definition(temp.path(), "broken", BROKEN);
    let dirs = profile_only(temp.path());
    let report = validate_definitions(
        &dirs,
        Some("broken"),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.definitions.len(), 1);
    assert!(matches!(
        validate_definitions(
            &dirs,
            Some("missing"),
            crate::definitions::NeedsJudge::Exactly(None)
        ),
        Err(DefinitionError::NotFound(_))
    ));
}

#[test]
fn no_definitions_render_a_plain_line() {
    let temp = TempDir::new().unwrap();
    let report = validate_definitions(
        &profile_only(temp.path()),
        None,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.render(), "No workflow definitions found.\n");
    assert_eq!(report.error_count(), 0);
}

#[test]
fn new_writes_the_minimal_template_and_it_validates_clean() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    let created = new_definition(Some(&profile), Some("Ship the thing")).unwrap();
    assert_eq!(created.name, "Ship the thing");
    assert_eq!(created.dir, profile.join("ship-the-thing"));
    assert_eq!(created.file, created.dir.join(DEFINITION_FILE));
    assert!(created.file.is_file());

    let report = validate_definitions(
        &profile_only(&profile),
        None,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.definitions.len(), 1);
    assert_eq!(report.definitions[0].name, "Ship the thing");
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(report.warning_count(), 0, "{}", report.render());
    assert!(report.render().contains("Ship the thing (profile)"));
}

#[test]
fn the_new_template_has_healing_on_and_parses() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    let created = new_definition(Some(&profile), Some("Heal me")).unwrap();
    let text = fs::read_to_string(&created.file).unwrap();
    assert!(text.contains("\n[heal]\nenabled = true\n"), "{text}");
    let parsed = bongos_workflow_model::definition::parse(&text).unwrap();
    let heal = parsed.heal.expect("the template has a [heal] table");
    assert_eq!(heal.enabled.map(|enabled| enabled.value), Some(true));
}

#[test]
fn new_without_a_name_numbers_the_default() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    assert_eq!(next_free_name(&profile), DEFAULT_NAME);
    assert_eq!(
        new_definition(Some(&profile), None).unwrap().name,
        DEFAULT_NAME
    );
    assert_eq!(
        new_definition(Some(&profile), None).unwrap().name,
        format!("{DEFAULT_NAME}-2")
    );
    assert_eq!(next_free_name(&profile), format!("{DEFAULT_NAME}-3"));
}

#[test]
fn new_refuses_bad_names_existing_names_and_directories_and_never_overwrites() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    for bad in ["", "   ", "!!!", "a\nb", &"x".repeat(200)] {
        assert!(
            matches!(
                new_definition(Some(&profile), Some(bad)),
                Err(DefinitionError::InvalidName(_))
            ),
            "{bad:?}"
        );
    }
    assert!(!profile.exists(), "a refused name creates nothing");
    assert!(matches!(
        new_definition(None, Some("x")),
        Err(DefinitionError::NoProfileDir)
    ));

    let created = new_definition(Some(&profile), Some("Alpha")).unwrap();
    let before = fs::read_to_string(&created.file).unwrap();
    assert!(matches!(
        new_definition(Some(&profile), Some("Alpha")),
        Err(DefinitionError::NameTaken(..))
    ));
    // The same directory name with another name: the directory exists.
    assert!(matches!(
        new_definition(Some(&profile), Some("alpha")),
        Err(DefinitionError::DirectoryExists(_))
    ));
    assert_eq!(fs::read_to_string(&created.file).unwrap(), before);

    // A name that needs quoting still yields a definition that parses back to the same name.
    let quoted = new_definition(Some(&profile), Some("say \"hi\" \\ there")).unwrap();
    let report = validate_definitions(
        &profile_only(&profile),
        Some("say \"hi\" \\ there"),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(quoted.name, "say \"hi\" \\ there");
}

#[test]
fn definition_path_resolves_by_name_and_takes_the_first_by_name() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("workflows");
    let dirs = profile_only(&profile);
    assert!(matches!(
        definition_path(&dirs, None),
        Err(DefinitionError::NoDefinitions)
    ));
    let beta = new_definition(Some(&profile), Some("beta")).unwrap();
    let alpha = new_definition(Some(&profile), Some("alpha")).unwrap();
    assert_eq!(definition_path(&dirs, Some("beta")).unwrap(), beta.file);
    assert_eq!(definition_path(&dirs, None).unwrap(), alpha.file);
    assert!(matches!(
        definition_path(&dirs, Some("gamma")),
        Err(DefinitionError::NotFound(_))
    ));
}

#[test]
fn a_project_definition_shadows_a_profile_one_of_the_same_name() {
    let temp = TempDir::new().unwrap();
    let profile = temp.path().join("profile");
    let project = temp.path().join("project");
    write_definition(&profile, "x", &BROKEN.replace("broken", "same"));
    write_definition(&project, "y", &BROKEN.replace("broken", "same"));
    let dirs = LayerDirs {
        profile: Some(profile),
        project: Some(project.clone()),
        ..LayerDirs::default()
    };
    assert_eq!(
        definition_path(&dirs, Some("same")).unwrap(),
        project.join("y").join(DEFINITION_FILE)
    );
}

/// An agent node asking for 12 turns, which the default ceiling allows.
const TWELVE_TURNS: &str = "schema = 1\n\
name = \"turns\"\n\
start = \"work\"\n\
\n\
[nodes.work]\n\
kind = \"agent\"\n\
prompt = \"work.md\"\n\
max_turns = 12\n\
output = { summary = { type = \"text\" } }\n\
routes = [{ to = \"done\" }]\n\
\n\
[ends.done]\n\
kind = \"success\"\n";

#[test]
fn a_lowered_ceiling_setting_changes_the_verdict() {
    let temp = TempDir::new().unwrap();
    write_definition(temp.path(), "turns", TWELVE_TURNS);
    fs::write(temp.path().join("turns").join("work.md"), "Do it\n").unwrap();
    let dirs = profile_only(temp.path());

    let default = ValidationContext::default();
    let report = validate_definitions_in(
        &dirs,
        None,
        &default,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.error_count(), 0, "{}", report.render());

    let lowered = ValidationContext {
        ceilings: Ceilings {
            max_turns: 5,
            ..Ceilings::default()
        },
        ..ValidationContext::default()
    };
    let report = validate_definitions_in(
        &dirs,
        None,
        &lowered,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.error_count(), 1, "{}", report.render());
    assert!(report.render().contains("max_turns"), "{}", report.render());
}

#[test]
fn a_project_definition_overrides_a_shipped_one_of_the_same_name() {
    let temp = TempDir::new().unwrap();
    let shipped = temp.path().join("shipped");
    let project = temp.path().join("project");
    write_definition(&shipped, "turns", TWELVE_TURNS);
    write_definition(&project, "turns", TWELVE_TURNS);
    let dirs = LayerDirs {
        shipped: Some(shipped),
        project: Some(project.clone()),
        ..LayerDirs::default()
    };
    let report = validate_definitions(
        &dirs,
        Some("turns"),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.definitions[0].layer, Layer::Project);
    assert_eq!(report.definitions[0].dir, project.join("turns"));
}

#[test]
fn the_definitions_dir_setting_replaces_the_default_profile_layer() {
    let home = Path::new("/home/a");
    assert_eq!(profile_layer_dir(home, None), profile_dir(home));
    assert_eq!(
        profile_layer_dir(home, Some(Path::new("/srv/flows"))),
        Path::new("/srv/flows")
    );
}

/// A hook that reports a problem on a definition named `hooked`, and nothing on any other.
fn hooked_names_are_refused(
    definition: &bongos_workflow_model::Definition,
    source: &dyn DefinitionSource,
) -> Vec<bongos_workflow_model::Diagnostic> {
    if definition.name != "hooked" {
        return Vec::new();
    }
    vec![bongos_workflow_model::Diagnostic {
        node: None,
        line: 2,
        severity: Severity::Error,
        message: format!(
            "hooked in {}",
            bongos_workflow_model::hook_folder(definition)
        ) + if source.read("workflows/hooked/workflow.toml").is_ok() {
            " (own file read)"
        } else {
            ""
        },
    }]
}

#[test]
fn validation_hooks_add_their_diagnostics_to_workflow_validate() {
    let temp = TempDir::new().unwrap();
    let text = BROKEN.replace("\"broken\"", "\"hooked\"");
    write_definition(temp.path(), "hooked", &text);
    write_definition(temp.path(), "broken", BROKEN);
    let mut rules = bongos_project_repo::DefinitionRuleSet::new();
    rules.add_hook(bongos_workflow_model::ValidationHook::new(
        hooked_names_are_refused,
    ));
    rules.add_hook(bongos_workflow_model::ValidationHook::new(
        hooked_names_are_refused,
    ));
    let report = validate_definitions_in(
        &profile_only(temp.path()),
        None,
        &ValidationContext::default(),
        &rules,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let hooked = report
        .definitions
        .iter()
        .find(|definition| definition.name == "hooked")
        .unwrap();
    let messages: Vec<_> = hooked
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.starts_with("hooked"))
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["hooked in workflows/hooked (own file read)"],
        "added twice, run once"
    );
    assert_eq!(hooked.diagnostics[0].line, 2, "in line order");
    let broken = report
        .definitions
        .iter()
        .find(|definition| definition.name == "broken")
        .unwrap();
    assert!(
        broken
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.message.starts_with("hooked"))
    );
}

#[test]
fn two_loads_of_one_definition_give_equal_nodes_with_the_schema_stored() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("flow");
    fs::create_dir_all(dir.join("schemas")).unwrap();
    let document = r#"{"type":"object","required":["summary"],"properties":{"summary":{"type":"string"},"report":{"type":"object"}}}"#;
    fs::write(dir.join("schemas/result.json"), document).unwrap();
    fs::write(
        dir.join(DEFINITION_FILE),
        "schema = 1\nname = \"flow\"\nstart = \"a\"\n[nodes.a]\nkind = \"agent\"\nprompt = \"p\"\noutput_schema = \"schemas/result.json\"\nroutes = [{ to = \"done\" }]\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let resolved = Resolved {
        name: "flow".to_string(),
        layer: Layer::Profile,
        dir,
        overrides: Vec::new(),
    };
    let load = || {
        crate::definitions::check_parsed_in(
            &resolved,
            ValidationContext::default(),
            crate::definitions::NeedsJudge::Exactly(None),
            |_, _| {},
        )
    };
    let (first_report, first) = load();
    let (_, second) = load();
    assert!(first_report.load_error.is_none());
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.nodes, second.nodes);
    let node = &first.nodes[0];
    assert_eq!(
        node.schema.document(),
        &serde_json::from_str::<serde_json::Value>(document).unwrap()
    );
    assert_eq!(node.output.len(), 2);
}

/// A definition whose node takes its output from `schemas/result.json` and may use a GitHub MCP
/// server; `prompt` is the prompt file it names.
fn source_fixture(prompt: &str) -> String {
    format!(
        "schema = 1\n\
name = \"triage\"\n\
start = \"work\"\n\
\n\
[nodes.work]\n\
kind = \"agent\"\n\
prompt = \"{prompt}\"\n\
allowed_tools = [\"Read\", \"mcp__github__*\"]\n\
output_schema = \"schemas/result.json\"\n\
routes = [{{ to = \"done\" }}]\n\
\n\
[ends.done]\n\
kind = \"success\"\n"
    )
}

const RESULT_SCHEMA: &str =
    r#"{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"]}"#;

fn fixture_files(prompt: &str) -> [(&'static str, String); 3] {
    [
        ("triage/workflow.toml", source_fixture(prompt)),
        ("triage/work.md", "Do it\n".to_string()),
        ("triage/schemas/result.json", RESULT_SCHEMA.to_string()),
    ]
}

fn memory_fixture(prompt: &str) -> DefinitionFiles {
    let mut files = DefinitionFiles::new();
    for (path, text) in fixture_files(prompt) {
        files.insert(path, text);
    }
    files
}

fn github_installed() -> MachineContext {
    MachineContext {
        mcp_servers: [(
            AgentKind::Claude,
            ["github".to_string()].into_iter().collect(),
        )]
        .into_iter()
        .collect(),
        ..MachineContext::default()
    }
}

#[test]
fn a_filesystem_source_and_a_memory_source_give_equal_reports() {
    let temp = TempDir::new().unwrap();
    for (path, text) in fixture_files("missing.md") {
        let file = temp.path().join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }
    let files = memory_fixture("missing.md");
    let context = ValidationContext::default();
    let from_disk = validate_definitions_from(
        &FsSource::new(temp.path()),
        None,
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let from_memory = validate_definitions_from(
        &crate::memory_source::MemorySource::new(&files),
        None,
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(from_disk, from_memory);
    assert_eq!(from_disk.definitions.len(), 1);
    assert!(from_disk.error_count() > 0, "{}", from_disk.render());
}

#[test]
fn an_output_schema_document_that_exists_only_in_memory_validates() {
    let files = memory_fixture("work.md");
    let context = ValidationContext::default().with_machine(github_installed());
    let report = validate_definitions_from(
        &crate::memory_source::MemorySource::new(&files),
        Some("triage"),
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.error_count(), 0, "{}", report.render());
    assert_eq!(files.reads_of("triage/schemas/result.json"), 1);
}

#[test]
fn a_project_definition_naming_the_retired_agent_is_one_error_on_its_node() {
    let mut files = DefinitionFiles::new();
    let retired = source_fixture("work.md").replace(
        "kind = \"agent\"\n",
        "kind = \"agent\"\nagent = \"codex\"\n",
    );
    files.insert("workflows/triage/workflow.toml", retired);
    files.insert("workflows/triage/work.md", "Do it\n".to_string());
    files.insert(
        "workflows/triage/schemas/result.json",
        RESULT_SCHEMA.to_string(),
    );
    let context = ValidationContext::default().with_machine(github_installed());
    let report = validate_project_definitions_judging(
        &crate::memory_source::MemorySource::new(&files),
        None,
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(report.definitions.len(), 1, "{}", report.render());
    let errors: Vec<_> = report.definitions[0]
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == Severity::Error)
        .collect();
    assert_eq!(errors.len(), 1, "{}", report.render());
    assert_eq!(errors[0].node.as_deref(), Some("work"));
    assert_eq!(errors[0].message, RETIRED_AGENT_TEXT);
}

#[test]
fn a_missing_prompt_file_is_reported_with_its_line() {
    let files = memory_fixture("missing.md");
    let context = ValidationContext::default().with_machine(github_installed());
    let report = validate_definitions_from(
        &crate::memory_source::MemorySource::new(&files),
        None,
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let diagnostics = &report.definitions[0].diagnostics;
    let found = diagnostics
        .iter()
        .find(|diagnostic| diagnostic.message.contains("missing.md"))
        .unwrap_or_else(|| panic!("{}", report.render()));
    assert_eq!(found.line, 7, "{}", report.render());
}

#[test]
fn an_mcp_server_problem_follows_the_machine_part() {
    let files = memory_fixture("work.md");
    let source = crate::memory_source::MemorySource::new(&files);
    let mentions_server = |context: &ValidationContext| {
        validate_definitions_from(
            &source,
            None,
            context,
            &bongos_project_repo::DefinitionRuleSet::new(),
            crate::definitions::NeedsJudge::Exactly(None),
        )
        .unwrap()
        .render()
        .contains("MCP server 'github'")
    };
    let bare = ValidationContext::default();
    assert!(mentions_server(&bare));
    assert!(!mentions_server(
        &bare.clone().with_machine(github_installed())
    ));
    assert_eq!(bare.machine_part(), MachineContext::default());
    assert_eq!(
        ValidationContext::from_parts(bare.definitions_part(), bare.machine_part()),
        bare
    );
}

#[test]
fn no_file_is_read_twice_in_one_validation() {
    let files = memory_fixture("work.md");
    let context = ValidationContext::default().with_machine(github_installed());
    validate_definitions_from(
        &crate::memory_source::MemorySource::new(&files),
        None,
        &context,
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert!(files.reads() > 0);
    for path in files.paths() {
        assert!(files.reads_of(path) <= 1, "{path} was read twice");
    }
    let source = crate::memory_source::MemorySource::new(&files);
    assert_eq!(
        source.read("nope").unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
}

/// A hook that reads through the `workflows` branch of the hook view: it lists the root and reads
/// a sibling definition's file.
fn reads_the_workflows_folder(
    _definition: &bongos_workflow_model::Definition,
    source: &dyn DefinitionSource,
) -> Vec<bongos_workflow_model::Diagnostic> {
    let listed = source.list("").unwrap_or_default();
    let sibling = source
        .read("workflows/sibling/notes.md")
        .unwrap_or_default();
    vec![bongos_workflow_model::Diagnostic {
        node: None,
        line: 1,
        severity: Severity::Error,
        message: format!(
            "listed {}; sibling {}",
            listed.join(","),
            String::from_utf8_lossy(&sibling).trim()
        ),
    }]
}

/// A hook that needs the project's `lanes/` folder, as the lane hook does.
fn needs_the_lane_table(
    _definition: &bongos_workflow_model::Definition,
    source: &dyn DefinitionSource,
) -> Vec<bongos_workflow_model::Diagnostic> {
    match source.read("lanes/lanes.toml") {
        Ok(_) => vec![bongos_workflow_model::Diagnostic {
            node: None,
            line: 1,
            severity: Severity::Error,
            message: "lane table read".to_string(),
        }],
        Err(_) => Vec::new(),
    }
}

#[test]
fn source_hooks_see_the_workflows_folder_but_not_the_lane_table() {
    let mut files = memory_fixture("work.md");
    files.insert("sibling/notes.md".to_string(), "beside\n".to_string());
    let mut rules = bongos_project_repo::DefinitionRuleSet::new();
    rules.add_hook(bongos_workflow_model::ValidationHook::new(
        reads_the_workflows_folder,
    ));
    rules.add_hook(bongos_workflow_model::ValidationHook::new(
        needs_the_lane_table,
    ));
    let report = validate_definitions_from(
        &crate::memory_source::MemorySource::new(&files),
        Some("triage"),
        &ValidationContext::default().with_machine(github_installed()),
        &rules,
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let messages: Vec<&str> = report.definitions[0]
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(messages.len(), 1, "{messages:?}");
    // The listing is the source's own files under `workflows/`, sorted; the hook that needs the
    // lane table, a policy file or `project.toml` reports nothing from a workflows-rooted source.
    assert!(
        messages[0].starts_with("listed workflows/sibling/notes.md,"),
        "{messages:?}"
    );
    assert!(messages[0].ends_with("; sibling beside"), "{messages:?}");
    assert!(
        !messages
            .iter()
            .any(|message| message.contains("lane table"))
    );
}

#[test]
fn a_refusal_text_is_the_same_through_the_source_path() {
    let temp = TempDir::new().unwrap();
    write_definition(temp.path(), "broken", BROKEN);
    let from_disk = validate_definitions_in(
        &profile_only(temp.path()),
        Some("broken"),
        &ValidationContext::default(),
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    let from_source = validate_definitions_from(
        &FsSource::new(temp.path()),
        Some("broken"),
        &ValidationContext::default(),
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    )
    .unwrap();
    assert_eq!(
        from_disk.definitions[0].first_error(),
        from_source.definitions[0].first_error()
    );
    assert!(from_source.definitions[0].first_error().is_some());
    let missing = validate_definitions_from(
        &FsSource::new(temp.path()),
        Some("nope"),
        &ValidationContext::default(),
        &bongos_project_repo::DefinitionRuleSet::new(),
        crate::definitions::NeedsJudge::Exactly(None),
    );
    assert!(matches!(missing, Err(DefinitionError::NotFound(_))));
}

#[test]
fn check_parsed_in_reports_one_rule_for_one_files_mistake() {
    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("flow");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join(DEFINITION_FILE),
        "schema = 1\nname = \"flow\"\nstart = \"only\"\n[nodes.only]\nkind = \"program\"\nuse = \"wait\"\nfiles = [{ name = \"timings\", path = \"out/timings.json\" }]\nroutes = [{ to = \"done\" }]\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let resolved = Resolved {
        name: "flow".to_string(),
        layer: Layer::Profile,
        dir,
        overrides: Vec::new(),
    };
    let base = ValidationContext {
        branch_files: true,
        ..ValidationContext::default()
    };
    let (report, definition) = crate::definitions::check_parsed_in(
        &resolved,
        base,
        crate::definitions::NeedsJudge::Exactly(None),
        |_, _| {},
    );
    assert!(definition.is_some());
    assert!(report.load_error.is_none());
    assert_eq!(report.diagnostics.len(), 1, "{:?}", report.diagnostics);
    let found = &report.diagnostics[0];
    assert_eq!(found.node.as_deref(), Some("only"));
    assert_eq!(found.line, 7);
    assert_eq!(found.message, "files: node 'only' is not in a fan branch");
}

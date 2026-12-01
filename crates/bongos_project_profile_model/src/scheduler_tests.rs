use crate::scheduler::{Adapter, Context, RenderError, Slot, parse_adapter, shipped, trigger_exec};

fn context(trigger: &str, slots: Vec<Slot>) -> Context {
    Context {
        project: "0123456789ab".to_string(),
        project_name: "My \"App\"".to_string(),
        profile: "laptop".to_string(),
        trigger: trigger.to_string(),
        exec: trigger_exec("/opt/bongos app/bin/bongos", trigger, "0123456789ab"),
        slots,
        catch_up: true,
        home: "/home/kyle".to_string(),
        xdg_config_home: "/home/kyle/.config".to_string(),
        user: "kyle".to_string(),
        uid: 1000,
    }
}

fn at(hour: u8, minute: u8, weekday: Option<u8>) -> Slot {
    Slot::At {
        hour,
        minute,
        weekday,
    }
}

fn adapter(name: &str) -> Adapter {
    shipped()
        .into_iter()
        .find(|adapter| adapter.name == name)
        .unwrap_or_else(|| panic!("no shipped adapter {name}"))
}

#[test]
fn both_shipped_adapters_parse_and_validate() {
    let names: Vec<String> = shipped().into_iter().map(|adapter| adapter.name).collect();
    assert_eq!(names, ["systemd-user", "launchd-agent"]);
    assert!(adapter("launchd-agent").logged_out.is_none());
    assert!(adapter("systemd-user").logged_out.is_some());
}

#[test]
fn two_slots_render_two_calendar_lines_and_weekdays_render_the_day() {
    let rendered = adapter("systemd-user")
        .render(&context(
            "nightly",
            vec![
                at(2, 30, None),
                at(14, 5, Some(1)),
                Slot::Every { seconds: 90 },
            ],
        ))
        .unwrap();
    assert_eq!(
        rendered.slots,
        "OnCalendar=*-*-* 02:30:00\nOnCalendar=Mon *-*-* 14:05:00\n\
         OnUnitActiveSec=90s\nOnBootSec=90s"
    );
    let timer = &rendered.files[0];
    assert!(
        timer
            .path
            .ends_with("/systemd/user/bongos-0123456789ab-laptop-nightly.timer")
    );
    assert!(
        timer
            .contents
            .contains("OnCalendar=*-*-* 02:30:00\nOnCalendar=Mon")
    );
    assert!(timer.contents.contains("Persistent=true"));
    assert_eq!(rendered.unit, "bongos-0123456789ab-laptop-nightly");
}

#[test]
fn a_quote_in_a_name_is_escaped_and_the_unit_name_stays_plain() {
    let rendered = adapter("systemd-user")
        .render(&context("say \"hi\"%", vec![at(1, 0, None)]))
        .unwrap();
    assert_eq!(rendered.unit, "bongos-0123456789ab-laptop-say--hi--");
    let timer = &rendered.files[0].contents;
    assert!(timer.contains("trigger say \\\"hi\\\"%% of project My \\\"App\\\""));
    assert_eq!(timer.matches('\n').count(), timer.lines().count());
    assert!(rendered.activate[1].contains(&format!("{}.timer", rendered.unit)));
}

#[test]
fn the_service_is_oneshot_and_quotes_the_command() {
    let mut context = context("n", vec![at(1, 0, None)]);
    context.exec.push("a$b %c".to_string());
    let rendered = adapter("systemd-user").render(&context).unwrap();
    let service = &rendered.files[1].contents;
    assert!(service.contains("Type=oneshot"));
    assert!(service.contains("KillMode=process"));
    assert!(service.contains(
        "ExecStart=\"/opt/bongos app/bin/bongos\" \"trigger\" \"fire\" \"n\" \"--scheduled\" \
         \"--project\" \"0123456789ab\" \"a$$b %%c\"\n"
    ));
}

#[test]
fn a_plist_abandons_the_process_group_and_escapes_xml() {
    let mut context = context("n<&>", vec![at(9, 5, None), at(10, 0, Some(0))]);
    context.exec = vec!["/bin/b&b".to_string()];
    let rendered = adapter("launchd-agent").render(&context).unwrap();
    assert_eq!(rendered.label, "bongos.0123456789ab.laptop.n---");
    let plist = &rendered.files[0];
    assert_eq!(
        plist.path,
        "/home/kyle/Library/LaunchAgents/bongos.0123456789ab.laptop.n---.plist"
    );
    assert!(
        plist
            .contents
            .contains("<key>AbandonProcessGroup</key>\n<true/>")
    );
    assert!(plist.contents.contains("<string>/bin/b&amp;b</string>"));
    assert!(
        plist
            .contents
            .contains("<key>Hour</key><integer>9</integer>")
    );
    assert!(
        plist
            .contents
            .contains("<key>Weekday</key><integer>0</integer>")
    );
    assert_eq!(
        rendered.activate,
        [vec![
            "launchctl".to_string(),
            "bootstrap".to_string(),
            "gui/1000".to_string(),
            plist.path.clone()
        ]]
    );
    assert_eq!(
        rendered.deactivate[0][2],
        "gui/1000/bongos.0123456789ab.laptop.n---"
    );
    assert!(rendered.logged_out.is_none());
    assert_eq!(
        adapter("launchd-agent").render(&crate::scheduler::Context {
            slots: vec![Slot::Every { seconds: 5 }],
            ..context
        }),
        Err(RenderError::SlotNotSupported("every"))
    );
}

#[test]
fn a_file_command_runs_once_per_file_and_an_xdg_path_outside_home_renders() {
    let text = r#"
schema = 1
name = "fake"
os = "linux"
unit = "u-{trigger}"
[[file]]
path = "{xdg_config_home}/a/{unit}.one"
template = "one {exec_quoted}"
[[file]]
path = "{home}/b/{unit}.two"
template = "two"
[slot]
at = "{HH}{MM}"
at_day = "{Dow}{dow_num}"
every = "{seconds}"
join = ","
[commands]
activate = [["tool", "add", "{file}"], ["tool", "go"]]
deactivate = [["tool", "rm", "{unit}"]]
status = ["tool", "st"]
enabled_pattern = "on"
next_pattern = "next (.+)"
"#;
    let adapter = parse_adapter("fake.toml", text).unwrap();
    let mut context = context("t", vec![at(1, 2, None), at(3, 4, Some(5))]);
    context.xdg_config_home = "/srv/cfg".to_string();
    let rendered = adapter.render(&context).unwrap();
    assert_eq!(rendered.files[0].path, "/srv/cfg/a/u-t.one");
    assert_eq!(rendered.slots, "0102,Fri5");
    assert_eq!(
        rendered.activate,
        [
            vec!["tool", "add", "/srv/cfg/a/u-t.one"],
            vec!["tool", "add", "/home/kyle/b/u-t.two"],
            vec!["tool", "go"]
        ]
    );
    assert!(rendered.after_remove.is_empty());
}

fn refused(edit: impl Fn(&str) -> String) -> String {
    let base = crate::scheduler::shipped_text("systemd-user").unwrap();
    parse_adapter("x.toml", &edit(base)).unwrap_err().reason
}

#[test]
fn the_validator_refuses_bad_adapters() {
    let reason = refused(|text| text.replace("{unit}.timer\"]]", "{nope}.timer\"]]"));
    assert!(reason.contains("{nope}"), "{reason}");
    let reason = refused(|text| text.replace("{slots}", "{file}"));
    assert!(reason.contains("{file}"), "{reason}");
    let reason = refused(|text| {
        text.replace(
            "deactivate = [[\"systemctl\", \"--user\", \"disable\", \"--now\", \"{unit}.timer\"]]",
            "deactivate = \"systemctl disable\"",
        )
    });
    assert!(!reason.is_empty());
    let reason = refused(|text| text.replace("daemon-reload\"], [", "daemon-reload\"], [], ["));
    assert!(reason.contains("needs a program"), "{reason}");
    let reason = refused(|text| text.replacen("{xdg_config_home}", "/etc", 1));
    assert!(reason.contains("must start with"), "{reason}");
    let reason = refused(|text| text.replace("schema = 1", "schema = 2"));
    assert!(reason.contains("schema 2"), "{reason}");
    let reason = refused(|text| text.replace("Linger=yes", "Linger=(yes"));
    assert!(reason.contains("bad pattern"), "{reason}");
    let reason = refused(|text| text.replace("{HH}:{MM}:00\"\nat_day", "{seconds}\"\nat_day"));
    assert!(reason.contains("{seconds}"), "{reason}");
}

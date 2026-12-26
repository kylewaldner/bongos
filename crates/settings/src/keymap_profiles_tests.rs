//! The leader rows derived from an Emacs keymap: which rows qualify and how each leader rewrites
//! keys and contexts.

use serde_json::{Value, json};

use crate::{Leader, leader_bindings};

const FIXTURE: &str = r#"[
  // A comment, as the real assets have.
  {
    "context": "Editor",
    "bindings": {
      "ctrl-c ;": "emacs::CommentDwim",
      "ctrl-x ctrl-s": "workspace::Save",
    },
  },
  {
    "context": "Editor && prompts",
    "bindings": {
      "ctrl-c ctrl-c": "prompts::Send",
      "ctrl-c ctrl-n": "prompts::New",
    },
  },
  {
    "context": "Workspace",
    "bindings": {
      "alt-x": "command_palette::Toggle",
      "ctrl-c": "menu::Cancel",
      "ctrl-c w w": "work::Show",
      "ctrl-c w g e": "project::Edit",
      "ctrl-c c n": "chat::New",
      "ctrl-c x": null,
      "ctrl-c f r": ["workflow::Run", { "id": 3 }],
      "ctrl-c t": ["terminal::SendKeystroke", "ctrl-c"],
      "ctrl-x ctrl-c": "bongos::Quit",
    },
  },
  {
    "context": "Terminal",
    "bindings": {
      "ctrl-c": ["terminal::SendKeystroke", "ctrl-c"],
      "ctrl-c ctrl-x": "workspace::Save",
    },
  },
  {
    "context": "ChatBuffer > Terminal",
    "bindings": {
      "ctrl-c c n": "chat::New",
    },
  },
]"#;

fn derive(leader: Leader, macos: bool) -> Value {
    let json = leader_bindings(FIXTURE, leader, macos).unwrap();
    serde_json::from_str(&json).unwrap()
}

#[test]
fn vscode_rows_on_linux() {
    assert_eq!(
        derive(Leader::VsCode, false),
        json!([
            {
                "context": "Editor && prompts",
                "bindings": {
                    "ctrl-k b ctrl-c": "prompts::Send",
                    "ctrl-k b ctrl-n": "prompts::New",
                },
            },
            {
                "context": "Workspace",
                "bindings": {
                    "ctrl-k b w w": "work::Show",
                    "ctrl-k b w g e": "project::Edit",
                    "ctrl-k b c n": "chat::New",
                    "ctrl-k b f r": ["workflow::Run", { "id": 3 }],
                },
            },
        ])
    );
}

#[test]
fn vscode_rows_on_macos_use_cmd_k_b() {
    let derived = derive(Leader::VsCode, true);
    let keys: Vec<(&str, &str)> = derived
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|section| {
            let context = section["context"].as_str().unwrap();
            section["bindings"]
                .as_object()
                .unwrap()
                .keys()
                .map(move |key| (context, key.as_str()))
        })
        .collect();
    assert_eq!(
        keys,
        [
            ("Editor && prompts", "cmd-k b ctrl-c"),
            ("Editor && prompts", "cmd-k b ctrl-n"),
            ("Workspace", "cmd-k b w w"),
            ("Workspace", "cmd-k b w g e"),
            ("Workspace", "cmd-k b c n"),
            ("Workspace", "cmd-k b f r"),
        ]
    );
}

#[test]
fn vim_space_rows_scope_to_vim_control() {
    for macos in [false, true] {
        assert_eq!(
            derive(Leader::VimSpace, macos),
            json!([
                {
                    "context": "(Editor && prompts) && VimControl && !menu",
                    "bindings": {
                        "space ctrl-c": "prompts::Send",
                        "space ctrl-n": "prompts::New",
                    },
                },
                {
                    "context": "VimControl && !menu",
                    "bindings": {
                        "space w w": "work::Show",
                        "space w g e": "project::Edit",
                        "space c n": "chat::New",
                        "space f r": ["workflow::Run", { "id": 3 }],
                    },
                },
            ]),
            "macos={macos}"
        );
    }
}

#[test]
fn skipped_rows_derive_nothing() {
    for leader in [Leader::VsCode, Leader::VimSpace] {
        let json = leader_bindings(FIXTURE, leader, false).unwrap();
        for absent in [
            "emacs::",
            "terminal::",
            "Terminal",
            "null",
            "menu::Cancel",
            "bongos::Quit",
            "workspace::Save",
            "command_palette",
        ] {
            assert!(!json.contains(absent), "{leader:?}: {absent} in {json}");
        }
    }
}

#[test]
fn just_one_space_is_the_only_emacs_action_derived() {
    let source = r#"[{ "context": "Workspace", "bindings": {
        "ctrl-c space": "emacs::JustOneSpace",
        "ctrl-c ;": "emacs::CommentDwim",
    } }]"#;
    let derived: Value =
        serde_json::from_str(&leader_bindings(source, Leader::VsCode, false).unwrap()).unwrap();
    assert_eq!(
        derived,
        json!([{
            "context": "Workspace",
            "bindings": { "ctrl-k b space": "emacs::JustOneSpace" },
        }])
    );
}

#[test]
fn output_is_deterministic_and_empty_input_derives_nothing() {
    for leader in [Leader::VsCode, Leader::VimSpace] {
        assert_eq!(
            leader_bindings(FIXTURE, leader, false).unwrap(),
            leader_bindings(FIXTURE, leader, false).unwrap()
        );
        assert_eq!(
            serde_json::from_str::<Value>(&leader_bindings("", leader, false).unwrap()).unwrap(),
            json!([])
        );
    }
}

#[test]
fn each_terminal_command_derives_and_other_terminal_actions_stay_skipped() {
    let rows: Vec<(String, &str)> = crate::TERMINAL_COMMAND_ACTIONS
        .iter()
        .enumerate()
        .map(|(index, name)| (format!("ctrl-c t {}", (b'a' + index as u8) as char), *name))
        .collect();
    assert_eq!(rows.len(), 12);
    let mut bindings = String::new();
    for (keys, name) in &rows {
        bindings.push_str(&format!("\"{keys}\": \"{name}\",\n"));
    }
    bindings.push_str("\"ctrl-c t z\": \"terminal::SendKeystroke\",\n");
    bindings.push_str("\"ctrl-c t y\": [\"terminal::SendText\", \"x\"],\n");
    bindings.push_str("\"ctrl-c t x\": \"terminal::Copy\",\n");
    let source = format!(r#"[{{ "context": "Workspace", "bindings": {{ {bindings} }} }}]"#);
    for (leader, prefix, context) in [
        (Leader::VsCode, "ctrl-k b", "Workspace"),
        (Leader::VimSpace, "space", "VimControl && !menu"),
    ] {
        let derived: Value =
            serde_json::from_str(&leader_bindings(&source, leader, false).unwrap()).unwrap();
        let section = &derived.as_array().unwrap()[0];
        assert_eq!(section["context"], context);
        let bound = section["bindings"].as_object().unwrap();
        assert_eq!(bound.len(), 12, "{leader:?}");
        for (keys, name) in &rows {
            let tail = keys.strip_prefix("ctrl-c ").unwrap();
            assert_eq!(bound[&format!("{prefix} {tail}")], *name, "{leader:?}");
        }
    }
}

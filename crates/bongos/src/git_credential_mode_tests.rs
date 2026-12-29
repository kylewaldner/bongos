use std::io::Cursor;

use super::answer_if_invoked;

fn run(args: &[&str], value: Option<&str>) -> (Option<i32>, String) {
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let mut stdin = Cursor::new(b"protocol=https\nhost=github.com\n\n".to_vec());
    let lookup = |_: &str| value.map(str::to_string);
    let mut out = Vec::new();
    let code = answer_if_invoked(&args, &mut stdin, &lookup, &mut out);
    (code, String::from_utf8(out).unwrap())
}

#[test]
fn get_prints_the_username_and_the_token() {
    let (code, out) = run(&["--git-credential", "TOKEN_VAR", "get"], Some("tok-1"));
    assert_eq!(code, Some(0));
    assert_eq!(out, "username=x-access-token\npassword=tok-1\n");
}

#[test]
fn get_with_an_unset_variable_prints_nothing_and_fails() {
    let (code, out) = run(&["--git-credential", "TOKEN_VAR", "get"], None);
    assert_eq!((code, out.as_str()), (Some(1), ""));
}

#[test]
fn store_prints_nothing() {
    let (code, out) = run(&["--git-credential", "TOKEN_VAR", "store"], Some("tok-1"));
    assert_eq!((code, out.as_str()), (Some(0), ""));
}

#[test]
fn a_missing_name_is_a_usage_error() {
    let (code, out) = run(&["--git-credential"], Some("tok-1"));
    assert_eq!((code, out.as_str()), (Some(2), ""));
}

#[test]
fn ordinary_arguments_are_not_this_mode() {
    let (code, out) = run(&["src/main.rs"], Some("tok-1"));
    assert_eq!((code, out.as_str()), (None, ""));
    assert_eq!(run(&[], None).0, None);
}

use super::*;

#[test]
fn user_info_url_keeps_the_url() {
    for target in [
        Target::Inbox,
        Target::Run("run 1/x".to_string()),
        Target::Gate {
            run: "r".to_string(),
            node: "n".to_string(),
        },
    ] {
        let info = user_info_url(&target);
        assert_eq!(info[0].1, target.url());
        assert_eq!(Target::from_url(&info[0].1), Some(target));
    }
}

#[test]
fn user_info_holds_only_the_url_key() {
    let info = user_info_url(&Target::Lanes);
    assert_eq!(info.len(), 1);
    assert_eq!(info[0].0, "url");
}

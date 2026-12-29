use crate::SecretValue;

#[test]
fn a_secret_value_never_prints_itself() {
    let value = SecretValue::new("hunter2");
    assert_eq!(format!("{value}"), "<secret value>");
    assert_eq!(format!("{value:?}"), "<secret value>");
    assert_eq!(format!("{:?}", vec![value.clone()]), "[<secret value>]");
    assert_eq!(value.expose(), "hunter2");
    assert_eq!(value, SecretValue::new(String::from("hunter2")));
    assert_ne!(value, SecretValue::new("other"));
}

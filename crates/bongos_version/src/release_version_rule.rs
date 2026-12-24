// Shared by build.rs and the library through `include!`, so one rule is built and tested once.

/// Checks a `BONGOS_RELEASE_VERSION` value: unset or empty is fine (a dev build), anything else
/// must be `X.Y.Z` with digits only and no leading zeros (`0` alone is fine). Returns the message
/// to fail the build with.
#[allow(dead_code)]
fn check_release_version(value: Option<&str>) -> Result<(), String> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let parts: Vec<&str> = value.split('.').collect();
    let valid = parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (*part == "0" || !part.starts_with('0'))
        });
    if valid {
        Ok(())
    } else {
        Err(format!(
            "BONGOS_RELEASE_VERSION must be X.Y.Z, got `{value}`"
        ))
    }
}

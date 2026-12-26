use crate::sink::Undelivered;

/// The macOS notification permission state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacPermission {
    NotDetermined,
    Denied,
    Authorized,
    Provisional,
}

/// One way to show a notification on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacPath {
    NotificationCenter,
    Osascript,
    Log,
}

/// Which paths to try, in order, and whether to ask for permission first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacPlan {
    pub request_authorization: bool,
    pub paths: Vec<MacPath>,
    pub reason: Option<String>,
}

pub fn mac_plan(bundled: bool, permission: MacPermission, osascript: bool) -> MacPlan {
    let (request_authorization, center, reason) = if !bundled {
        (false, false, Some(Undelivered::NotBundled.reason()))
    } else {
        match permission {
            MacPermission::NotDetermined => (true, true, None),
            MacPermission::Denied => (false, false, Some(Undelivered::PermissionDenied.reason())),
            MacPermission::Authorized | MacPermission::Provisional => (false, true, None),
        }
    };
    let mut paths = Vec::new();
    if center {
        paths.push(MacPath::NotificationCenter);
    }
    if osascript {
        paths.push(MacPath::Osascript);
    }
    paths.push(MacPath::Log);
    MacPlan {
        request_authorization,
        paths,
        reason,
    }
}

#[cfg(test)]
#[path = "mac_plan_tests.rs"]
mod tests;

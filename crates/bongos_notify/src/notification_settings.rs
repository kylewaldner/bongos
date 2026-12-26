use bongos_notify_model::{InboxKinds, Policy};
use settings::{RegisterSetting, Settings, SettingsContent};

/// The `notifications` settings, as the policy every event is decided by.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct NotificationSettings {
    pub policy: Policy,
}

const DEFINED: &str = "default.json defines every `notifications` setting";

impl Settings for NotificationSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let notifications = content.notifications.clone().expect(DEFINED);
        let kinds = notifications.inbox_kinds.expect(DEFINED);
        Self {
            policy: Policy {
                enabled: notifications.enabled.expect(DEFINED),
                lane_gates: notifications.lane_gates.expect(DEFINED),
                inbox: notifications.inbox.expect(DEFINED),
                runs: notifications.runs.expect(DEFINED),
                inbox_kinds: InboxKinds {
                    decision_default: kinds.decision_default.expect(DEFINED),
                    workflow_healed: kinds.workflow_healed.expect(DEFINED),
                    manual_check: kinds.manual_check.expect(DEFINED),
                    run_finished: kinds.run_finished.expect(DEFINED),
                    run_failed: kinds.run_failed.expect(DEFINED),
                    run_waiting: kinds.run_waiting.expect(DEFINED),
                    diagram_binding_stale: kinds.diagram_binding_stale.expect(DEFINED),
                    rebase_needed: kinds.rebase_needed.expect(DEFINED),
                    pr_closed_outside: kinds.pr_closed_outside.expect(DEFINED),
                    other: kinds.other.expect(DEFINED),
                },
                sound: notifications.sound.expect(DEFINED),
                when_focused: notifications.when_focused.expect(DEFINED),
            },
        }
    }
}

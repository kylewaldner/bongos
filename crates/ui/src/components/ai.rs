mod configured_api_card;

pub use configured_api_card::*;

#[cfg(test)]
mod tests {
    /// The agent UI removal deleted these components; none may be registered again.
    #[test]
    fn removed_agent_components_are_not_registered() {
        component::init();
        // The default component name is the full type path; compare the last segment.
        let registered: Vec<String> = component::components()
            .sorted_components()
            .iter()
            .map(|component| {
                let name = component.name();
                name.rsplit("::").next().unwrap_or(&name).to_string()
            })
            .collect();
        assert!(
            registered
                .iter()
                .any(|name| name == "ConfiguredApiCard"),
            "the registry was read"
        );
        for removed in [
            "ThreadItem",
            "AgentSetupButton",
            "AiSettingItem",
            "SkillsIllustration",
        ] {
            assert!(
                registered.iter().all(|name| name != removed),
                "{removed} is still registered"
            );
        }
    }
}

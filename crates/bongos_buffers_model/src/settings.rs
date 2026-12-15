/// Default for `BuffersSettings::enabled`.
pub const DEFAULT_ENABLED: bool = false;
/// Default for `BuffersSettings::max_hidden_live_processes`.
pub const DEFAULT_MAX_HIDDEN_LIVE_PROCESSES: usize = 8;
/// Default for `BuffersSettings::keep_parsed_hidden_files`.
pub const DEFAULT_KEEP_PARSED_HIDDEN_FILES: usize = 32;
/// Smallest allowed value of the hidden live process limit.
pub const MIN_HIDDEN_LIVE_PROCESSES: usize = 1;
/// Largest allowed value of the hidden live process limit.
pub const MAX_HIDDEN_LIVE_PROCESSES: usize = 64;

/// Settings for the buffer list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuffersSettings {
    /// Whether the buffer list is on.
    pub enabled: bool,
    /// How many hidden buffers may keep a live process.
    pub max_hidden_live_processes: usize,
    /// How many hidden clean file buffers keep their parsed state.
    pub keep_parsed_hidden_files: usize,
}

impl Default for BuffersSettings {
    fn default() -> Self {
        Self {
            enabled: DEFAULT_ENABLED,
            max_hidden_live_processes: DEFAULT_MAX_HIDDEN_LIVE_PROCESSES,
            keep_parsed_hidden_files: DEFAULT_KEEP_PARSED_HIDDEN_FILES,
        }
    }
}

impl BuffersSettings {
    /// Returns the settings with every limit forced into its allowed range.
    pub fn clamped(self) -> Self {
        Self {
            max_hidden_live_processes: clamp_max_hidden_live_processes(
                self.max_hidden_live_processes,
            ),
            ..self
        }
    }
}

/// Clamps a hidden live process limit into `1..=64`.
pub fn clamp_max_hidden_live_processes(n: usize) -> usize {
    n.clamp(MIN_HIDDEN_LIVE_PROCESSES, MAX_HIDDEN_LIVE_PROCESSES)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_clamp() {
        assert_eq!(clamp_max_hidden_live_processes(0), 1);
        assert_eq!(clamp_max_hidden_live_processes(100), 64);
        assert_eq!(clamp_max_hidden_live_processes(8), 8);
        let s = BuffersSettings {
            max_hidden_live_processes: 0,
            ..Default::default()
        };
        assert_eq!(s.clamped().max_hidden_live_processes, 1);
        assert_eq!(
            BuffersSettings::default().clamped(),
            BuffersSettings::default()
        );
    }
}

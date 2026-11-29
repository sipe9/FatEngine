//! Compile-time description of the running build (configuration and enabled features).

use std::fmt;

/// What this binary was built as. Fixed at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInfo {
    /// Configuration name passed by `fe build` (`debug`, `development`, `test`, `shipping`),
    /// or `unspecified` for plain `cargo` builds.
    pub config: &'static str,
    /// Editor-build code paths (editor-standalone / editor). Never set in packaged builds.
    pub editor: bool,
    /// Console, cvars, debug draw, profiler UI.
    pub dev_tools: bool,
    /// Test/agent automation hooks (MCP server from M1).
    pub automation: bool,
    /// Tracy profiling.
    pub profiling: bool,
    /// `debug_assertions` enabled.
    pub debug_assertions: bool,
}

/// The build information of this binary.
pub const BUILD: BuildInfo = BuildInfo {
    config: env!("FE_BUILD_CONFIG"),
    editor: cfg!(feature = "editor"),
    dev_tools: cfg!(feature = "dev_tools"),
    automation: cfg!(feature = "automation"),
    profiling: cfg!(feature = "profiling"),
    debug_assertions: cfg!(debug_assertions),
};

impl BuildInfo {
    /// Names of the enabled build features, in a stable order.
    pub fn feature_names(&self) -> Vec<&'static str> {
        [
            (self.editor, "editor"),
            (self.dev_tools, "dev_tools"),
            (self.automation, "automation"),
            (self.profiling, "profiling"),
        ]
        .into_iter()
        .filter_map(|(on, name)| on.then_some(name))
        .collect()
    }
}

impl fmt::Display for BuildInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let features = self.feature_names();
        let features = if features.is_empty() {
            "none".to_owned()
        } else {
            features.join(",")
        };
        write!(f, "config={} features={features}", self.config)?;
        if self.debug_assertions {
            write!(f, " debug_assertions")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_names_follow_flags() {
        let info = BuildInfo {
            config: "test",
            editor: false,
            dev_tools: true,
            automation: true,
            profiling: false,
            debug_assertions: false,
        };
        assert_eq!(info.feature_names(), vec!["dev_tools", "automation"]);
        assert_eq!(
            info.to_string(),
            "config=test features=dev_tools,automation"
        );
    }

    #[test]
    fn display_without_features() {
        let info = BuildInfo {
            config: "shipping",
            editor: false,
            dev_tools: false,
            automation: false,
            profiling: false,
            debug_assertions: false,
        };
        assert_eq!(info.to_string(), "config=shipping features=none");
    }
}

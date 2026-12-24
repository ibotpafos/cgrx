//! Toolset presets for the CGRX MCP server.
//!
//! Minimal, standard and full control which tools the server advertises.

use serde::Deserialize;
use std::str::FromStr;

/// Controls which MCP tool surface the server advertises.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpMode {
    /// Compact stateful JS REPL surface (`execute`, `search`, `describe`).
    #[default]
    Code,
    /// Legacy individual MCP tools (`minimal`, `standard`, or `full` toolset).
    Classic,
}

impl McpMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Classic => "classic",
        }
    }
}

impl FromStr for McpMode {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim().to_ascii_lowercase().as_str() {
            "code" | "code-mode" | "code_mode" | "repl" => Ok(Self::Code),
            "classic" | "legacy" | "tools" => Ok(Self::Classic),
            other => Err(format!("unknown MCP mode: {other}")),
        }
    }
}

impl std::fmt::Display for McpMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Resolve the MCP mode with `CGRX_MCP_MODE` taking precedence over `--mode`.
#[must_use]
pub fn resolve_mcp_mode(env_value: Option<&str>, cli_value: Option<&str>) -> McpMode {
    if let Some(raw) = env_value {
        let value = raw.trim();
        if !value.is_empty() {
            return McpMode::from_str(value).unwrap_or_else(|error| {
                eprintln!("warning: {error}; falling back to code");
                McpMode::Code
            });
        }
    }
    if let Some(raw) = cli_value {
        return raw.parse().unwrap_or_else(|error| {
            eprintln!("warning: {error}; falling back to code");
            McpMode::Code
        });
    }
    McpMode::default()
}

/// Resolve read-only mode from `CGRX_READ_ONLY` or `--read-only`.
#[must_use]
pub fn resolve_read_only(env_value: Option<&str>, cli_flag: bool) -> bool {
    if cli_flag {
        return true;
    }
    env_value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Controls how much of each tool result is returned in `structuredContent`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResponseProfile {
    /// Return the complete machine-readable result alongside compact text.
    Full,
    /// Return the compact model-visible projection in both result channels.
    TokenEfficient,
    /// Return the compact projection only as structured content.
    StructuredOnly,
}

impl Default for ResponseProfile {
    fn default() -> Self {
        Self::TokenEfficient
    }
}

impl ResponseProfile {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::TokenEfficient => "token-efficient",
            Self::StructuredOnly => "structured-only",
        }
    }
}

impl FromStr for ResponseProfile {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim().to_ascii_lowercase().as_str() {
            "full" => Ok(Self::Full),
            "token-efficient" | "token_efficient" | "compact" => Ok(Self::TokenEfficient),
            "structured-only" => Ok(Self::StructuredOnly),
            other => Err(format!("unknown response profile: {other}")),
        }
    }
}

impl std::fmt::Display for ResponseProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Resolve the response profile with environment configuration taking precedence.
#[must_use]
pub fn resolve_response_profile(
    env_value: Option<&str>,
    cli_value: Option<&str>,
) -> ResponseProfile {
    if let Some(raw) = env_value {
        let value = raw.trim();
        if !value.is_empty() {
            return ResponseProfile::from_str(value).unwrap_or_else(|error| {
                eprintln!("warning: {error}; falling back to token-efficient");
                ResponseProfile::TokenEfficient
            });
        }
    }
    if let Some(raw) = cli_value {
        return raw.parse().unwrap_or_else(|error| {
            eprintln!("warning: {error}; falling back to token-efficient");
            ResponseProfile::TokenEfficient
        });
    }
    ResponseProfile::default()
}

/// The set of tools exposed by the MCP server.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Toolset {
    /// Read/search tools only.
    Minimal,
    /// `minimal` + orient/expand/architecture and memory record/update/forget.
    Standard,
    /// All tools.
    Full,
}

impl Default for Toolset {
    fn default() -> Self {
        Self::Standard
    }
}

impl Toolset {
    /// All tool names included in this preset.
    #[must_use]
    pub const fn names(self) -> &'static [&'static str] {
        match self {
            Self::Minimal => &[
                "status",
                "memory_recall",
                "search_graph",
                "get_outline",
                "trace_path",
                "find_usages",
                "get_code_snippet",
                "check_index_coverage",
                "check_framework_gates",
                "check_security_gates",
            ],
            Self::Standard => &[
                "status",
                "memory_recall",
                "search_graph",
                "get_outline",
                "trace_path",
                "find_usages",
                "get_code_snippet",
                "check_index_coverage",
                "orient",
                "prepare_task_context",
                "prepare_change_plan",
                "prepare_edit_bundle",
                "diagnose_failure",
                "prepare_fix",
                "generate_test_plan",
                "review_change",
                "find_implementation_examples",
                "analyze_change_impact",
                "validate_change",
                "papr_search_calls",
                "memory_record",
                "memory_record_batch",
                "memory_update",
                "memory_forget",
                "expand",
                "get_architecture",
                "check_framework_gates",
                "check_security_gates",
            ],
            Self::Full => &[
                "status",
                "memory_recall",
                "search_graph",
                "get_outline",
                "trace_path",
                "find_usages",
                "get_code_snippet",
                "check_index_coverage",
                "orient",
                "prepare_task_context",
                "prepare_change_plan",
                "prepare_edit_bundle",
                "diagnose_failure",
                "prepare_fix",
                "generate_test_plan",
                "review_change",
                "find_implementation_examples",
                "analyze_change_impact",
                "validate_change",
                "papr_search_calls",
                "memory_record",
                "memory_record_batch",
                "memory_update",
                "memory_forget",
                "expand",
                "get_architecture",
                "scan_risks",
                "check_change_gates",
                "check_repository_gates",
                "ingest_runtime_evidence",
                "suggest_refactors",
                "list_quality_candidates",
                "get_candidate_details",
                "get_quality_index_status",
                "update_quality_candidate_status",
                "check_framework_gates",
                "check_security_gates",
            ],
        }
    }

    /// Returns `true` if the given tool is enabled in this preset.
    #[must_use]
    pub fn allows(self, tool: &str) -> bool {
        self.names().contains(&tool)
    }

    /// Human-readable label for the preset.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Standard => "standard",
            Self::Full => "full",
        }
    }
}

impl FromStr for Toolset {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        match input.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "standard" => Ok(Self::Standard),
            "full" => Ok(Self::Full),
            other => Err(format!("unknown toolset preset: {other}")),
        }
    }
}

impl<'de> Deserialize<'de> for Toolset {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        Self::from_str(&input).map_err(serde::de::Error::custom)
    }
}

impl std::fmt::Display for Toolset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

/// Parse a [`Toolset`] from an environment variable or CLI argument, falling back
/// to a default when unset.
///
/// The `env_first` argument is checked first (e.g. `CGRX_TOOLSET`); if it is
/// unset or empty, `cli_value` (e.g. `--toolset standard`) is used. If neither
/// is provided, the default is `Standard`.
#[must_use]
pub fn resolve_toolset(env_value: Option<&str>, cli_value: Option<&str>) -> Toolset {
    if let Some(raw) = env_value {
        let value = raw.trim();
        if !value.is_empty() {
            return Toolset::from_str(value).unwrap_or_else(|error| {
                eprintln!("warning: {error}; falling back to standard");
                Toolset::Standard
            });
        }
    }
    if let Some(raw) = cli_value {
        return raw.parse().unwrap_or_else(|error| {
            eprintln!("warning: {error}; falling back to standard");
            Toolset::Standard
        });
    }
    Toolset::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_standard() {
        assert_eq!(Toolset::default(), Toolset::Standard);
    }

    #[test]
    fn minimal_is_read_only() {
        let names = Toolset::Minimal.names();
        assert!(names.contains(&"status"));
        assert!(names.contains(&"search_graph"));
        assert!(names.contains(&"get_outline"));
        assert!(names.contains(&"trace_path"));
        assert!(names.contains(&"find_usages"));
        assert!(names.contains(&"get_code_snippet"));
        assert!(names.contains(&"check_index_coverage"));
        assert!(names.contains(&"memory_recall"));
        for write in [
            "memory_record",
            "memory_record_batch",
            "memory_update",
            "memory_forget",
        ] {
            assert!(!names.contains(&write));
        }
        assert_eq!(names.len(), 10);
    }

    #[test]
    fn standard_includes_minimal_plus_navigation() {
        let names = Toolset::Standard.names();
        for minimal in Toolset::Minimal.names() {
            assert!(names.contains(minimal), "missing {minimal} in standard");
        }
        assert!(names.contains(&"orient"));
        assert!(names.contains(&"expand"));
        assert!(names.contains(&"get_architecture"));
        for memory in [
            "memory_record",
            "memory_record_batch",
            "memory_update",
            "memory_forget",
        ] {
            assert!(names.contains(&memory));
        }
        assert!(names.contains(&"prepare_task_context"));
        assert!(names.contains(&"prepare_change_plan"));
        assert!(names.contains(&"analyze_change_impact"));
        assert!(names.contains(&"validate_change"));
        assert!(names.contains(&"prepare_edit_bundle"));
        assert!(names.contains(&"diagnose_failure"));
        assert!(names.contains(&"review_change"));
        assert!(names.contains(&"find_implementation_examples"));
        assert!(names.contains(&"prepare_fix"));
        assert!(names.contains(&"generate_test_plan"));
        assert_eq!(names.len(), 28);
    }

    #[test]
    fn full_includes_everything() {
        let names = Toolset::Full.names();
        for standard in Toolset::Standard.names() {
            assert!(names.contains(standard), "missing {standard} in full");
        }
        assert!(names.contains(&"scan_risks"));
        assert!(names.contains(&"check_change_gates"));
        assert!(names.contains(&"check_repository_gates"));
        assert!(names.contains(&"ingest_runtime_evidence"));
        assert!(!names.contains(&"find_similar"));
        assert!(!names.contains(&"detect_dead_code"));
        assert!(!names.contains(&"prepare_candidate_patch"));
        assert!(names.contains(&"suggest_refactors"));
        assert_eq!(names.len(), 37);
    }

    #[test]
    fn allows_respects_preset() {
        assert!(Toolset::Minimal.allows("status"));
        assert!(!Toolset::Minimal.allows("scan_risks"));
        assert!(!Toolset::Minimal.allows("orient"));

        assert!(Toolset::Standard.allows("orient"));
        assert!(!Toolset::Standard.allows("scan_risks"));

        assert!(Toolset::Full.allows("scan_risks"));
        assert!(Toolset::Full.allows("suggest_refactors"));
    }

    #[test]
    fn parse_case_insensitive() {
        assert_eq!("minimal".parse::<Toolset>().unwrap(), Toolset::Minimal);
        assert_eq!("STANDARD".parse::<Toolset>().unwrap(), Toolset::Standard);
        assert_eq!("  full  ".parse::<Toolset>().unwrap(), Toolset::Full);
    }

    #[test]
    fn parse_invalid() {
        assert!("bogus".parse::<Toolset>().is_err());
        assert!("".parse::<Toolset>().is_err());
    }

    #[test]
    fn resolve_prefers_env_over_cli() {
        assert_eq!(
            resolve_toolset(Some("minimal"), Some("full")),
            Toolset::Minimal
        );
    }

    #[test]
    fn resolve_falls_back_to_cli() {
        assert_eq!(resolve_toolset(None, Some("full")), Toolset::Full);
    }

    #[test]
    fn resolve_defaults_to_standard() {
        assert_eq!(resolve_toolset(None, None), Toolset::Standard);
        assert_eq!(resolve_toolset(Some(""), None), Toolset::Standard);
    }

    #[test]
    fn resolve_invalid_env_falls_back() {
        assert_eq!(resolve_toolset(Some("bogus"), None), Toolset::Standard);
    }

    #[test]
    fn label_matches_name() {
        assert_eq!(Toolset::Minimal.label(), "minimal");
        assert_eq!(Toolset::Standard.label(), "standard");
        assert_eq!(Toolset::Full.label(), "full");
    }

    #[test]
    fn deserialize_from_string() {
        let t: Toolset = serde_json::from_str("\"minimal\"").unwrap();
        assert_eq!(t, Toolset::Minimal);
    }

    #[test]
    fn response_profile_defaults_to_token_efficient() {
        assert_eq!(ResponseProfile::default(), ResponseProfile::TokenEfficient);
        assert_eq!(
            resolve_response_profile(None, None),
            ResponseProfile::TokenEfficient
        );
    }

    #[test]
    fn response_profile_accepts_compact_alias_and_prefers_environment() {
        assert_eq!(
            "compact".parse::<ResponseProfile>().unwrap(),
            ResponseProfile::TokenEfficient
        );
        assert_eq!(
            resolve_response_profile(Some("full"), Some("token-efficient")),
            ResponseProfile::Full
        );
    }

    #[test]
    fn mcp_mode_defaults_to_code_and_supports_classic_fallback() {
        assert_eq!(McpMode::default(), McpMode::Code);
        assert_eq!(resolve_mcp_mode(None, None), McpMode::Code);
        assert_eq!(resolve_mcp_mode(None, Some("classic")), McpMode::Classic);
        assert_eq!(
            resolve_mcp_mode(Some("classic"), Some("code")),
            McpMode::Classic
        );
        assert_eq!(resolve_mcp_mode(Some("repl"), None), McpMode::Code);
        assert_eq!(resolve_mcp_mode(Some("bogus"), None), McpMode::Code);
    }

    #[test]
    fn read_only_resolution_checks_cli_and_env() {
        assert!(!resolve_read_only(None, false));
        assert!(resolve_read_only(None, true));
        assert!(resolve_read_only(Some("1"), false));
        assert!(resolve_read_only(Some("true"), false));
        assert!(!resolve_read_only(Some("0"), false));
    }
}

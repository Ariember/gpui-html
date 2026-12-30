use serde::{Deserialize, Serialize};

/// Binary kibibyte unit (`1 KiB = 1,024` bytes).
pub const KIB_BYTES: usize = 1024;
/// Binary mebibyte unit (`1 MiB = 1,048,576` bytes).
pub const MIB_BYTES: usize = 1024 * 1024;

/// Default static-first preview mode.
pub const MODE_STATIC: &str = "static";
/// Script activation policy requiring an explicit user grant bound to a trusted revision.
pub const JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION: &str = "explicit_trusted_revision";
/// Policy value that denies access or disables a capability.
pub const POLICY_DENY: &str = "deny";
/// Policy value that permits access only when explicitly granted.
pub const POLICY_GRANTED_ONLY: &str = "granted_only";
/// Policy value that permits validated remote subresources without host credentials.
pub const POLICY_ALLOW_VALIDATED: &str = "allow_validated";

/// Upper bound on queued scenes per panel to enforce bounded memory usage.
pub const MAX_PENDING_SCENES_PER_PANEL: usize = 16;

/// Root TOML document wrapper matching the `[html]` section layout in
/// `docs/architecture/configuration.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HtmlConfigDocument {
    pub html: HtmlConfig,
}

/// Runtime configuration for `gpui-html` shared across protocol, engine, and host layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HtmlConfig {
    pub mode: String,
    pub max_visible_tabs: usize,
    pub max_warm_tabs: usize,
    pub warm_ttl_ms: u64,
    pub stream_coalesce_ms: u64,
    pub max_pending_scenes_per_panel: usize,
    pub cache: HtmlCacheConfig,
    pub javascript: HtmlJavaScriptConfig,
    pub resources: HtmlResourcesConfig,
}

impl Default for HtmlConfig {
    fn default() -> Self {
        Self {
            mode: MODE_STATIC.to_owned(),
            max_visible_tabs: 1,
            max_warm_tabs: 1,
            warm_ttl_ms: 15_000,
            stream_coalesce_ms: 100,
            max_pending_scenes_per_panel: 1,
            cache: HtmlCacheConfig::default(),
            javascript: HtmlJavaScriptConfig::default(),
            resources: HtmlResourcesConfig::default(),
        }
    }
}

/// Soft memory budgets (in binary MiB) for tracked CPU caches and window-scoped GPU textures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HtmlCacheConfig {
    pub source_mib: usize,
    pub scene_mib: usize,
    pub images_mib: usize,
    pub scratch_mib: usize,
    pub thumbnails_mib: usize,
    pub gpu_mib: usize,
}

impl Default for HtmlCacheConfig {
    fn default() -> Self {
        Self {
            source_mib: 8,
            scene_mib: 8,
            images_mib: 24,
            scratch_mib: 8,
            thumbnails_mib: 2,
            gpu_mib: 32,
        }
    }
}

/// Configuration for optional on-demand QuickJS helper sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HtmlJavaScriptConfig {
    pub activation: String,
    pub max_sessions: usize,
    pub runtime_mib: usize,
    pub stack_kib: usize,
    pub paused_ttl_ms: u64,
    pub handshake_timeout_ms: u64,
    pub shutdown_timeout_ms: u64,
}

impl Default for HtmlJavaScriptConfig {
    fn default() -> Self {
        Self {
            activation: JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION.to_owned(),
            max_sessions: 1,
            runtime_mib: 24,
            stack_kib: 512,
            paused_ttl_ms: 30_000,
            handshake_timeout_ms: 3_000,
            shutdown_timeout_ms: 1_000,
        }
    }
}

/// Access policy and concurrency limits for subresources and image decoding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HtmlResourcesConfig {
    pub remote: String,
    pub project_files: String,
    pub max_parallel_decodes: usize,
}

impl Default for HtmlResourcesConfig {
    fn default() -> Self {
        Self {
            remote: POLICY_DENY.to_owned(),
            project_files: POLICY_GRANTED_ONLY.to_owned(),
            max_parallel_decodes: 2,
        }
    }
}

/// Runtime invalidation and revocation requirements when updating `HtmlConfig`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HtmlConfigChangeImpact {
    pub requires_trim: bool,
    pub revokes_scripts: bool,
    pub revokes_remote_resources: bool,
    pub revokes_project_files: bool,
}

impl HtmlConfig {
    /// Validates all fields, rejecting invalid policy values, disallowed zeros, and overflows.
    pub fn validate(&self) -> Result<(), crate::HtmlError> {
        if self.mode != MODE_STATIC {
            return Err(invalid_config(format!(
                "html.mode must be {MODE_STATIC:?} (static-first; implicit interactive mode is \
                 forbidden), got {:?}",
                self.mode
            )));
        }

        if self.max_visible_tabs == 0 {
            return Err(invalid_config("html.max_visible_tabs must be >= 1, got 0"));
        }

        if self
            .max_visible_tabs
            .checked_add(self.max_warm_tabs)
            .is_none()
        {
            return Err(invalid_config(
                "html.max_visible_tabs + html.max_warm_tabs overflows usize",
            ));
        }

        if self.warm_ttl_ms == 0 {
            return Err(invalid_config(
                "html.warm_ttl_ms must be > 0 (0 is rejected to avoid unintended infinite TTL)",
            ));
        }

        if self.stream_coalesce_ms == 0 {
            return Err(invalid_config("html.stream_coalesce_ms must be > 0"));
        }

        if self.max_pending_scenes_per_panel == 0 {
            return Err(invalid_config(
                "html.max_pending_scenes_per_panel must be >= 1 (positive bounded value)",
            ));
        }

        if self.max_pending_scenes_per_panel > MAX_PENDING_SCENES_PER_PANEL {
            return Err(invalid_config(format!(
                "html.max_pending_scenes_per_panel must be <= {MAX_PENDING_SCENES_PER_PANEL}, \
                 got {}",
                self.max_pending_scenes_per_panel
            )));
        }

        if self
            .max_visible_tabs
            .checked_mul(self.max_pending_scenes_per_panel)
            .is_none()
        {
            return Err(invalid_config(
                "html.max_visible_tabs * html.max_pending_scenes_per_panel overflows usize",
            ));
        }

        self.cache.validate()?;
        self.javascript.validate()?;
        self.resources.validate()?;
        Ok(())
    }

    /// Parses either the `[html]` TOML document format or a flat `HtmlConfig` TOML table,
    /// then validates the resulting configuration.
    pub fn from_toml_str(input: &str) -> Result<Self, crate::HtmlError> {
        let mut table: toml::Table = toml::from_str(input)
            .map_err(|err| invalid_config(format!("failed to parse TOML: {err}")))?;

        let config: Self = if let Some(html_value) = table.remove("html") {
            if !table.is_empty() {
                let extra_keys: Vec<&str> = table.keys().map(String::as_str).collect();
                return Err(invalid_config(format!(
                    "unexpected top-level TOML keys alongside [html]: {}",
                    extra_keys.join(", ")
                )));
            }
            html_value
                .try_into()
                .map_err(|err| invalid_config(format!("invalid [html] configuration: {err}")))?
        } else {
            toml::Value::Table(table)
                .try_into()
                .map_err(|err| invalid_config(format!("invalid HTML configuration: {err}")))?
        };

        config.validate()?;
        Ok(config)
    }

    /// Exports this configuration in the documented `[html]` TOML format after validation.
    pub fn to_toml_document_string(&self) -> Result<String, crate::HtmlError> {
        self.validate()?;
        let document = HtmlConfigDocument { html: self.clone() };
        toml::to_string_pretty(&document)
            .map_err(|err| invalid_config(format!("failed to serialize TOML: {err}")))
    }

    /// Parses a JSON representation of `HtmlConfig` and validates it.
    pub fn from_json_str(input: &str) -> Result<Self, crate::HtmlError> {
        let config: Self = serde_json::from_str(input)
            .map_err(|err| invalid_config(format!("failed to parse JSON: {err}")))?;
        config.validate()?;
        Ok(config)
    }

    /// Serializes this configuration to JSON after validation.
    pub fn to_json_string(&self) -> Result<String, crate::HtmlError> {
        self.validate()?;
        serde_json::to_string(self)
            .map_err(|err| invalid_config(format!("failed to serialize JSON: {err}")))
    }

    /// Computes immediate trim and revocation actions required when applying `next`.
    pub fn change_impact(&self, next: &Self) -> HtmlConfigChangeImpact {
        let requires_trim = next.max_visible_tabs < self.max_visible_tabs
            || next.max_warm_tabs < self.max_warm_tabs
            || next.warm_ttl_ms < self.warm_ttl_ms
            || next.max_pending_scenes_per_panel < self.max_pending_scenes_per_panel
            || next.cache.source_mib < self.cache.source_mib
            || next.cache.scene_mib < self.cache.scene_mib
            || next.cache.images_mib < self.cache.images_mib
            || next.cache.scratch_mib < self.cache.scratch_mib
            || next.cache.thumbnails_mib < self.cache.thumbnails_mib
            || next.cache.gpu_mib < self.cache.gpu_mib
            || next.resources.max_parallel_decodes < self.resources.max_parallel_decodes;

        let revokes_scripts = js_activation_rank(&next.javascript.activation)
            < js_activation_rank(&self.javascript.activation)
            || next.javascript.max_sessions < self.javascript.max_sessions
            || next.javascript.runtime_mib < self.javascript.runtime_mib
            || next.javascript.stack_kib < self.javascript.stack_kib;

        let revokes_remote_resources =
            remote_policy_rank(&next.resources.remote) < remote_policy_rank(&self.resources.remote);

        let revokes_project_files = project_files_rank(&next.resources.project_files)
            < project_files_rank(&self.resources.project_files);

        HtmlConfigChangeImpact {
            requires_trim,
            revokes_scripts,
            revokes_remote_resources,
            revokes_project_files,
        }
    }
}

impl HtmlCacheConfig {
    /// Validates cache budgets, rejecting disallowed zeros and byte-conversion overflows.
    pub fn validate(&self) -> Result<(), crate::HtmlError> {
        let source = checked_mib_bytes("html.cache.source_mib", self.source_mib, false)?;
        let scene = checked_mib_bytes("html.cache.scene_mib", self.scene_mib, false)?;
        let images = checked_mib_bytes("html.cache.images_mib", self.images_mib, false)?;
        let scratch = checked_mib_bytes("html.cache.scratch_mib", self.scratch_mib, false)?;
        let thumbs = checked_mib_bytes("html.cache.thumbnails_mib", self.thumbnails_mib, true)?;

        let total_cpu = source
            .checked_add(scene)
            .and_then(|acc| acc.checked_add(images))
            .and_then(|acc| acc.checked_add(scratch))
            .and_then(|acc| acc.checked_add(thumbs))
            .ok_or_else(|| {
                invalid_config("sum of CPU cache budgets in html.cache overflows usize")
            })?;
        if u64::try_from(total_cpu).is_err() {
            return Err(invalid_config(
                "sum of CPU cache budgets in html.cache overflows u64",
            ));
        }

        let gpu = checked_mib_bytes("html.cache.gpu_mib", self.gpu_mib, false)?;
        if u64::try_from(gpu).is_err() {
            return Err(invalid_config(
                "html.cache.gpu_mib overflows u64 byte count",
            ));
        }

        Ok(())
    }

    pub fn source_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.source_mib)
    }

    pub fn scene_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.scene_mib)
    }

    pub fn images_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.images_mib)
    }

    pub fn scratch_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.scratch_mib)
    }

    pub fn thumbnails_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.thumbnails_mib)
    }

    /// Component-exclusive GPU texture budget in bytes (tracked independently of CPU caches).
    pub fn gpu_bytes(&self) -> Option<u64> {
        mib_to_u64_bytes(self.gpu_mib)
    }

    /// Sum of tracked CPU cache soft budgets in bytes (excludes `gpu_mib`).
    pub fn cpu_budget_bytes(&self) -> Option<u64> {
        self.source_bytes()?
            .checked_add(self.scene_bytes()?)?
            .checked_add(self.images_bytes()?)?
            .checked_add(self.scratch_bytes()?)?
            .checked_add(self.thumbnails_bytes()?)
    }
}

impl HtmlJavaScriptConfig {
    /// Validates script activation policy, concurrency, memory/stack caps, and timeouts.
    pub fn validate(&self) -> Result<(), crate::HtmlError> {
        if !matches!(
            self.activation.as_str(),
            JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION | POLICY_DENY
        ) {
            return Err(invalid_config(format!(
                "html.javascript.activation must be {JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION:?} \
                 or {POLICY_DENY:?}, got {:?}",
                self.activation
            )));
        }

        if self.max_sessions == 0 {
            return Err(invalid_config(
                "html.javascript.max_sessions must be >= 1 (disable scripts via build feature or \
                 activation policy)",
            ));
        }

        let runtime = checked_mib_bytes("html.javascript.runtime_mib", self.runtime_mib, false)?;
        if u64::try_from(runtime).is_err() {
            return Err(invalid_config(
                "html.javascript.runtime_mib overflows u64 byte count",
            ));
        }

        let stack = checked_kib_bytes("html.javascript.stack_kib", self.stack_kib)?;
        if u64::try_from(stack).is_err() {
            return Err(invalid_config(
                "html.javascript.stack_kib overflows u64 byte count",
            ));
        }

        if self.paused_ttl_ms == 0 {
            return Err(invalid_config("html.javascript.paused_ttl_ms must be > 0"));
        }

        if self.handshake_timeout_ms == 0 {
            return Err(invalid_config(
                "html.javascript.handshake_timeout_ms must be > 0",
            ));
        }

        if self.shutdown_timeout_ms == 0 {
            return Err(invalid_config(
                "html.javascript.shutdown_timeout_ms must be > 0",
            ));
        }

        Ok(())
    }

    pub fn runtime_bytes(&self) -> Option<usize> {
        self.runtime_mib.checked_mul(MIB_BYTES)
    }

    pub fn stack_bytes(&self) -> Option<usize> {
        self.stack_kib.checked_mul(KIB_BYTES)
    }

    pub fn allows_explicit_activation(&self) -> bool {
        self.activation == JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION
    }
}

impl HtmlResourcesConfig {
    /// Validates remote/project-file policies and parallel decode limit.
    pub fn validate(&self) -> Result<(), crate::HtmlError> {
        if !matches!(
            self.remote.as_str(),
            POLICY_DENY | POLICY_GRANTED_ONLY | POLICY_ALLOW_VALIDATED
        ) {
            return Err(invalid_config(format!(
                "html.resources.remote must be {POLICY_DENY:?}, {POLICY_GRANTED_ONLY:?}, or \
                 {POLICY_ALLOW_VALIDATED:?}, got {:?}",
                self.remote
            )));
        }

        if !matches!(
            self.project_files.as_str(),
            POLICY_GRANTED_ONLY | POLICY_DENY
        ) {
            return Err(invalid_config(format!(
                "html.resources.project_files must be {POLICY_GRANTED_ONLY:?} or {POLICY_DENY:?}, \
                 got {:?}",
                self.project_files
            )));
        }

        if self.max_parallel_decodes == 0 {
            return Err(invalid_config(
                "html.resources.max_parallel_decodes must be >= 1, got 0",
            ));
        }

        Ok(())
    }

    pub fn allows_remote(&self) -> bool {
        self.remote != POLICY_DENY
    }

    pub fn allows_project_files(&self) -> bool {
        self.project_files != POLICY_DENY
    }
}

fn invalid_config(message: impl Into<String>) -> crate::HtmlError {
    crate::HtmlError::InvalidConfig(message.into())
}

fn checked_mib_bytes(field: &str, mib: usize, allow_zero: bool) -> Result<usize, crate::HtmlError> {
    checked_unit_bytes(field, mib, MIB_BYTES, "MiB", allow_zero)
}

fn checked_kib_bytes(field: &str, kib: usize) -> Result<usize, crate::HtmlError> {
    checked_unit_bytes(field, kib, KIB_BYTES, "KiB", false)
}

fn checked_unit_bytes(
    field: &str,
    amount: usize,
    unit_bytes: usize,
    unit_name: &str,
    allow_zero: bool,
) -> Result<usize, crate::HtmlError> {
    if !allow_zero && amount == 0 {
        return Err(invalid_config(format!("{field} must be > 0")));
    }

    amount.checked_mul(unit_bytes).ok_or_else(|| {
        invalid_config(format!(
            "{field} ({amount} {unit_name}) overflows usize byte count"
        ))
    })
}

fn mib_to_u64_bytes(mib: usize) -> Option<u64> {
    let bytes = mib.checked_mul(MIB_BYTES)?;
    u64::try_from(bytes).ok()
}

fn js_activation_rank(policy: &str) -> u8 {
    match policy {
        POLICY_DENY => 0,
        JS_ACTIVATION_EXPLICIT_TRUSTED_REVISION => 1,
        _ => 2,
    }
}

fn remote_policy_rank(policy: &str) -> u8 {
    match policy {
        POLICY_DENY => 0,
        POLICY_GRANTED_ONLY => 1,
        POLICY_ALLOW_VALIDATED => 2,
        _ => 3,
    }
}

fn project_files_rank(policy: &str) -> u8 {
    match policy {
        POLICY_DENY => 0,
        POLICY_GRANTED_ONLY => 1,
        _ => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENTED_DEFAULT_TOML: &str = r#"[html]
mode = "static"
max_visible_tabs = 1
max_warm_tabs = 1
warm_ttl_ms = 15000
stream_coalesce_ms = 100
max_pending_scenes_per_panel = 1

[html.cache]
source_mib = 8
scene_mib = 8
images_mib = 24
scratch_mib = 8
thumbnails_mib = 2
gpu_mib = 32

[html.javascript]
activation = "explicit_trusted_revision"
max_sessions = 1
runtime_mib = 24
stack_kib = 512
paused_ttl_ms = 30000
handshake_timeout_ms = 3000
shutdown_timeout_ms = 1000

[html.resources]
remote = "deny"
project_files = "granted_only"
max_parallel_decodes = 2
"#;

    fn edited_config(edit: impl FnOnce(&mut HtmlConfig)) -> HtmlConfig {
        let mut cfg = HtmlConfig::default();
        edit(&mut cfg);
        cfg
    }

    fn assert_invalid_config<T>(result: Result<T, crate::HtmlError>, expected_fragment: &str) {
        match result {
            Ok(_) => panic!("expected InvalidConfig containing `{expected_fragment}`, got Ok"),
            Err(crate::HtmlError::InvalidConfig(message)) => {
                assert!(
                    message.contains(expected_fragment),
                    "expected InvalidConfig containing `{expected_fragment}`, got `{message}`"
                );
            }
            Err(_) => panic!("expected InvalidConfig containing `{expected_fragment}`"),
        }
    }

    #[test]
    fn default_config_matches_spec_and_validates() {
        let cfg = HtmlConfig::default();
        assert!(cfg.validate().is_ok());

        assert_eq!(cfg.mode, "static");
        assert_eq!(cfg.max_visible_tabs, 1);
        assert_eq!(cfg.max_warm_tabs, 1);
        assert_eq!(cfg.warm_ttl_ms, 15_000);
        assert_eq!(cfg.stream_coalesce_ms, 100);
        assert_eq!(cfg.max_pending_scenes_per_panel, 1);

        assert_eq!(cfg.cache.source_mib, 8);
        assert_eq!(cfg.cache.scene_mib, 8);
        assert_eq!(cfg.cache.images_mib, 24);
        assert_eq!(cfg.cache.scratch_mib, 8);
        assert_eq!(cfg.cache.thumbnails_mib, 2);
        assert_eq!(cfg.cache.gpu_mib, 32);

        assert_eq!(cfg.javascript.activation, "explicit_trusted_revision");
        assert_eq!(cfg.javascript.max_sessions, 1);
        assert_eq!(cfg.javascript.runtime_mib, 24);
        assert_eq!(cfg.javascript.stack_kib, 512);
        assert_eq!(cfg.javascript.paused_ttl_ms, 30_000);
        assert_eq!(cfg.javascript.handshake_timeout_ms, 3_000);
        assert_eq!(cfg.javascript.shutdown_timeout_ms, 1_000);

        assert_eq!(cfg.resources.remote, "deny");
        assert_eq!(cfg.resources.project_files, "granted_only");
        assert_eq!(cfg.resources.max_parallel_decodes, 2);
    }

    #[test]
    fn documented_toml_parses_to_default_and_round_trips() {
        let parsed = HtmlConfig::from_toml_str(DOCUMENTED_DEFAULT_TOML)
            .expect("documented default TOML should parse and validate");
        assert_eq!(parsed, HtmlConfig::default());

        let exported = parsed
            .to_toml_document_string()
            .expect("default config should serialize to TOML");
        assert!(exported.contains("[html]"));
        assert!(exported.contains("[html.cache]"));
        assert!(exported.contains("[html.javascript]"));
        assert!(exported.contains("[html.resources]"));

        let reparsed = HtmlConfig::from_toml_str(&exported)
            .expect("exported TOML should parse back identically");
        assert_eq!(reparsed, parsed);
    }

    #[test]
    fn partial_and_flat_toml_apply_defaults() {
        let partial_section = "[html]\nmax_visible_tabs = 2\nmax_warm_tabs = 0\n";
        let cfg = HtmlConfig::from_toml_str(partial_section)
            .expect("partial [html] TOML should inherit defaults");
        assert_eq!(cfg.max_visible_tabs, 2);
        assert_eq!(cfg.max_warm_tabs, 0);
        assert_eq!(cfg.warm_ttl_ms, 15_000);
        assert_eq!(cfg.cache, HtmlCacheConfig::default());

        let flat = "max_warm_tabs = 0\n\n[cache]\nthumbnails_mib = 0\n";
        let flat_cfg =
            HtmlConfig::from_toml_str(flat).expect("flat TOML without [html] wrapper should parse");
        assert_eq!(flat_cfg.max_warm_tabs, 0);
        assert_eq!(flat_cfg.cache.thumbnails_mib, 0);
        assert_eq!(flat_cfg.cache.images_mib, 24);

        let empty = HtmlConfig::from_toml_str("").expect("empty TOML should produce Default");
        assert_eq!(empty, HtmlConfig::default());
    }

    #[test]
    fn json_round_trip_and_invalid_json_rejection() {
        let cfg = edited_config(|c| {
            c.max_visible_tabs = 3;
            c.max_warm_tabs = 0;
            c.cache.thumbnails_mib = 0;
            c.javascript.activation = POLICY_DENY.to_owned();
        });

        let json = cfg
            .to_json_string()
            .expect("valid config should serialize to JSON");
        let decoded = HtmlConfig::from_json_str(&json)
            .expect("serialized JSON should deserialize and validate");
        assert_eq!(decoded, cfg);

        let invalid_json = r#"{"max_visible_tabs": 0}"#;
        assert_invalid_config(HtmlConfig::from_json_str(invalid_json), "max_visible_tabs");
    }

    #[test]
    fn rejects_disallowed_zero_values() {
        assert_invalid_config(
            edited_config(|c| c.max_visible_tabs = 0).validate(),
            "max_visible_tabs",
        );
        assert_invalid_config(
            edited_config(|c| c.warm_ttl_ms = 0).validate(),
            "warm_ttl_ms",
        );
        assert_invalid_config(
            edited_config(|c| c.stream_coalesce_ms = 0).validate(),
            "stream_coalesce_ms",
        );
        assert_invalid_config(
            edited_config(|c| c.max_pending_scenes_per_panel = 0).validate(),
            "max_pending_scenes_per_panel",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.source_mib = 0).validate(),
            "source_mib",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.scene_mib = 0).validate(),
            "scene_mib",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.images_mib = 0).validate(),
            "images_mib",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.scratch_mib = 0).validate(),
            "scratch_mib",
        );
        assert_invalid_config(edited_config(|c| c.cache.gpu_mib = 0).validate(), "gpu_mib");
        assert_invalid_config(
            edited_config(|c| c.javascript.max_sessions = 0).validate(),
            "max_sessions",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.runtime_mib = 0).validate(),
            "runtime_mib",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.stack_kib = 0).validate(),
            "stack_kib",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.paused_ttl_ms = 0).validate(),
            "paused_ttl_ms",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.handshake_timeout_ms = 0).validate(),
            "handshake_timeout_ms",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.shutdown_timeout_ms = 0).validate(),
            "shutdown_timeout_ms",
        );
        assert_invalid_config(
            edited_config(|c| c.resources.max_parallel_decodes = 0).validate(),
            "max_parallel_decodes",
        );
    }

    #[test]
    fn rejects_overflows_and_unbounded_values() {
        assert_invalid_config(
            edited_config(|c| {
                c.max_visible_tabs = usize::MAX;
                c.max_warm_tabs = 1;
            })
            .validate(),
            "overflows",
        );
        assert_invalid_config(
            edited_config(|c| {
                c.max_pending_scenes_per_panel = MAX_PENDING_SCENES_PER_PANEL + 1;
            })
            .validate(),
            "max_pending_scenes_per_panel",
        );
        assert_invalid_config(
            edited_config(|c| {
                c.max_visible_tabs = usize::MAX;
                c.max_warm_tabs = 0;
                c.max_pending_scenes_per_panel = 2;
            })
            .validate(),
            "overflows",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.source_mib = usize::MAX).validate(),
            "overflows",
        );

        let max_valid_mib = usize::MAX / MIB_BYTES;
        assert_invalid_config(
            edited_config(|c| {
                c.cache.source_mib = max_valid_mib;
                c.cache.scene_mib = 1;
            })
            .validate(),
            "overflows",
        );
        assert_invalid_config(
            edited_config(|c| c.cache.gpu_mib = usize::MAX).validate(),
            "overflows",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.runtime_mib = usize::MAX).validate(),
            "overflows",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.stack_kib = usize::MAX).validate(),
            "overflows",
        );
    }

    #[test]
    fn rejects_negative_and_unknown_toml_entries() {
        let negative_warm = "[html]\nmax_warm_tabs = -1\n";
        assert_invalid_config(HtmlConfig::from_toml_str(negative_warm), "html");

        let negative_ttl = "[html]\nwarm_ttl_ms = -100\n";
        assert_invalid_config(HtmlConfig::from_toml_str(negative_ttl), "html");

        let unknown_key = "[html]\nunknown_setting = 42\n";
        assert_invalid_config(HtmlConfig::from_toml_str(unknown_key), "unknown");

        let extra_root = "[html]\nmode = \"static\"\n\n[other]\nvalue = 1\n";
        assert_invalid_config(
            HtmlConfig::from_toml_str(extra_root),
            "unexpected top-level",
        );
    }

    #[test]
    fn validates_policy_strings_strictly() {
        assert_invalid_config(
            edited_config(|c| c.mode = "interactive".to_owned()).validate(),
            "html.mode",
        );
        assert_invalid_config(
            edited_config(|c| c.javascript.activation = "always".to_owned()).validate(),
            "html.javascript.activation",
        );

        let denied_js = edited_config(|c| c.javascript.activation = POLICY_DENY.to_owned());
        assert!(denied_js.validate().is_ok());
        assert!(!denied_js.javascript.allows_explicit_activation());

        assert_invalid_config(
            edited_config(|c| c.resources.remote = "allow_all".to_owned()).validate(),
            "html.resources.remote",
        );

        let allowed_remote =
            edited_config(|c| c.resources.remote = POLICY_ALLOW_VALIDATED.to_owned());
        assert!(allowed_remote.validate().is_ok());
        assert!(allowed_remote.resources.allows_remote());

        assert_invalid_config(
            edited_config(|c| c.resources.project_files = "all".to_owned()).validate(),
            "html.resources.project_files",
        );

        let denied_project = edited_config(|c| c.resources.project_files = POLICY_DENY.to_owned());
        assert!(denied_project.validate().is_ok());
        assert!(!denied_project.resources.allows_project_files());
    }

    #[test]
    fn binary_byte_helpers_keep_cpu_and_gpu_separate() {
        let cfg = HtmlConfig::default();
        assert_eq!(cfg.cache.source_bytes(), Some(8 * 1_048_576));
        assert_eq!(cfg.cache.scene_bytes(), Some(8 * 1_048_576));
        assert_eq!(cfg.cache.images_bytes(), Some(24 * 1_048_576));
        assert_eq!(cfg.cache.scratch_bytes(), Some(8 * 1_048_576));
        assert_eq!(cfg.cache.thumbnails_bytes(), Some(2 * 1_048_576));
        assert_eq!(cfg.cache.cpu_budget_bytes(), Some(50 * 1_048_576));
        assert_eq!(cfg.cache.gpu_bytes(), Some(32 * 1_048_576));

        assert_eq!(cfg.javascript.runtime_bytes(), Some(24 * 1_048_576));
        assert_eq!(cfg.javascript.stack_bytes(), Some(512 * 1024));
    }

    #[test]
    fn change_impact_detects_trim_and_permission_tightening() {
        let base = edited_config(|c| c.resources.remote = POLICY_ALLOW_VALIDATED.to_owned());
        assert_eq!(base.change_impact(&base), HtmlConfigChangeImpact::default());

        let mut tightened = base.clone();
        tightened.cache.images_mib = 12;
        tightened.javascript.activation = POLICY_DENY.to_owned();
        tightened.resources.remote = POLICY_DENY.to_owned();
        tightened.resources.project_files = POLICY_DENY.to_owned();

        let impact = base.change_impact(&tightened);
        assert!(impact.requires_trim);
        assert!(impact.revokes_scripts);
        assert!(impact.revokes_remote_resources);
        assert!(impact.revokes_project_files);
    }
}

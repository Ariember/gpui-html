use serde::{Deserialize, Serialize};

/// Default diagnostic sampling interval in milliseconds (`1000 ms`, once per second).
pub const DEFAULT_DIAGNOSTIC_SAMPLE_INTERVAL_MS: u64 = 1_000;
/// High-frequency benchmark sampling interval in milliseconds (`250 ms`).
pub const BENCHMARK_SAMPLE_INTERVAL_MS: u64 = 250;

/// Point-in-time read-only runtime metrics snapshot for diagnostics and benchmarking.
///
/// Unmeasured byte metrics remain `None` (serialized as JSON `null`) rather than `0`,
/// following the honest-null rule in `docs/design/observability-and-errors.md`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HtmlMetricsSnapshot {
    pub scenario: String,
    pub phase: String,
    pub run: usize,
    pub sample_ms: u64,
    pub host_private_commit_bytes: Option<u64>,
    pub helper_private_commit_bytes: Option<u64>,
    pub private_working_set_bytes: Option<u64>,
    pub gpu_dedicated_bytes: Option<u64>,
    pub gpu_shared_bytes: Option<u64>,
    pub active_docs: usize,
    pub warm_docs: usize,
    pub cold_tabs: usize,
    pub js_runtimes: usize,
    pub pending_scenes: usize,
    pub full_viewport_readbacks: u64,
    pub decoded_live_bytes: Option<u64>,
    pub scene_live_bytes: Option<u64>,
    pub stale_replies_dropped: u64,
    pub helper_processes: usize,
    pub helper_starts: u64,
    pub layouts: u64,
    pub frames: u64,
    pub paints: u64,
    pub viewport_physical_px: Option<[u32; 2]>,
    pub device_scale_milli: Option<u32>,
    /// Last measured stages of the active document and its first visible frame.
    pub timings: HtmlStageTimingsMs,
    /// Frame counter at first submission after the most recent activation.
    pub activation_frame: Option<u64>,
    /// High-water mark of synchronous component callbacks on the GPUI thread.
    pub longest_ui_task_ms: Option<u64>,
    /// Missing when the producer did not collect pool accounting.
    pub pools: Option<HtmlPoolSnapshot>,
}

impl HtmlMetricsSnapshot {
    /// Creates a snapshot with metadata populated, counters at `0`, and unmeasured byte metrics
    /// initialized to `None` (`null` in JSON).
    pub fn new(
        scenario: impl Into<String>,
        phase: impl Into<String>,
        run: usize,
        sample_ms: u64,
    ) -> Self {
        Self {
            scenario: scenario.into(),
            phase: phase.into(),
            run,
            sample_ms,
            ..Self::default()
        }
    }

    /// Returns the number of live documents currently retained (`active_docs + warm_docs`).
    pub fn live_docs(&self) -> usize {
        self.active_docs.saturating_add(self.warm_docs)
    }

    /// Returns the total number of tracked tabs across active, warm, and cold states.
    pub fn total_tabs(&self) -> usize {
        self.live_docs().saturating_add(self.cold_tabs)
    }

    /// Returns combined host + helper private commit bytes when honestly known.
    ///
    /// Returns `None` if host private commit was not sampled, if a helper process is running
    /// (`helper_processes > 0`) without a sampled helper commit value, or on `u64` overflow.
    pub fn total_private_commit_bytes(&self) -> Option<u64> {
        let host = self.host_private_commit_bytes?;
        match self.helper_private_commit_bytes {
            Some(helper) => host.checked_add(helper),
            None if self.helper_processes == 0 => Some(host),
            None => None,
        }
    }

    /// Serializes this snapshot to compact JSON (preserving `null` for `None` byte fields).
    pub fn to_json_string(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Serializes this snapshot to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Deserializes a snapshot from JSON, defaulting omitted optional counter fields to `0`.
    pub fn from_json_str(input: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(input)
    }
}

/// End-to-end rendering stage latencies in milliseconds.
///
/// Unmeasured stages remain `None` (serialized as JSON `null`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HtmlStageTimingsMs {
    pub parse: Option<u64>,
    pub style_layout: Option<u64>,
    pub extract: Option<u64>,
    pub upload: Option<u64>,
    pub paint: Option<u64>,
    pub first_visible: Option<u64>,
    pub ready_for_input: Option<u64>,
}

/// Global CPU pools. Window texture staging remains separate from GPU counters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HtmlPoolSnapshot {
    pub sources: HtmlPoolMetrics,
    pub scenes: HtmlPoolMetrics,
    pub decoded: HtmlPoolMetrics,
    pub thumbnails: HtmlPoolMetrics,
    /// Temporary decoder working space is reserved before decode. Its actual
    /// allocator usage is unknown, so it is not counted as decoded bytes.
    pub scratch_reserved_bytes: u64,
}

/// Accounting counters maintained per tracked memory pool.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HtmlPoolMetrics {
    /// Pending capacity, excluded from committed usage.
    pub reserved_bytes: u64,
    pub used_bytes: u64,
    pub peak_bytes: u64,
    pub evictable_bytes: u64,
    pub active_refs: usize,
}

/// Detailed attribution is requested separately, never serialized into the
/// routine benchmark stream. Shared resources can have multiple owners.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum HtmlResource {
    Source { domain: u64, digest: [u8; 32] },
    Scene { sequence: u64 },
    Thumbnail { sequence: u64 },
    Decoded(crate::ResourceId),
    Scratch(crate::ResourceId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtmlResourceUsage {
    /// Session owner, tab, generation, revision and layout.
    pub stamp: crate::Stamp,
    pub resource: HtmlResource,
    pub bytes: u64,
    pub reserved: bool,
    pub evictable: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENTED_SNAPSHOT_JSON: &str = r#"{
  "scenario": "six-static",
  "phase": "settled",
  "run": 1,
  "sample_ms": 30000,
  "host_private_commit_bytes": null,
  "helper_private_commit_bytes": null,
  "private_working_set_bytes": null,
  "gpu_dedicated_bytes": null,
  "gpu_shared_bytes": null,
  "active_docs": 1,
  "warm_docs": 0,
  "cold_tabs": 5,
  "js_runtimes": 0,
  "pending_scenes": 0,
  "full_viewport_readbacks": 0,
  "decoded_live_bytes": null,
  "scene_live_bytes": null,
  "stale_replies_dropped": 0
}"#;

    #[test]
    fn default_snapshot_preserves_honest_nulls_in_json() {
        let snapshot = HtmlMetricsSnapshot::default();
        assert_eq!(snapshot.host_private_commit_bytes, None);
        assert_eq!(snapshot.helper_private_commit_bytes, None);
        assert_eq!(snapshot.private_working_set_bytes, None);
        assert_eq!(snapshot.gpu_dedicated_bytes, None);
        assert_eq!(snapshot.gpu_shared_bytes, None);
        assert_eq!(snapshot.decoded_live_bytes, None);
        assert_eq!(snapshot.scene_live_bytes, None);

        let value: serde_json::Value = serde_json::to_value(&snapshot)
            .expect("snapshot should serialize to serde_json::Value");
        for field in [
            "host_private_commit_bytes",
            "helper_private_commit_bytes",
            "private_working_set_bytes",
            "gpu_dedicated_bytes",
            "gpu_shared_bytes",
            "decoded_live_bytes",
            "scene_live_bytes",
        ] {
            assert_eq!(
                value.get(field),
                Some(&serde_json::Value::Null),
                "unmeasured byte field `{field}` must serialize as JSON null"
            );
        }
    }

    #[test]
    fn deserializes_documented_json_snapshot() {
        let snapshot = HtmlMetricsSnapshot::from_json_str(DOCUMENTED_SNAPSHOT_JSON)
            .expect("documented snapshot JSON should deserialize");

        assert_eq!(snapshot.scenario, "six-static");
        assert_eq!(snapshot.phase, "settled");
        assert_eq!(snapshot.run, 1);
        assert_eq!(snapshot.sample_ms, 30_000);
        assert_eq!(snapshot.host_private_commit_bytes, None);
        assert_eq!(snapshot.helper_private_commit_bytes, None);
        assert_eq!(snapshot.private_working_set_bytes, None);
        assert_eq!(snapshot.gpu_dedicated_bytes, None);
        assert_eq!(snapshot.gpu_shared_bytes, None);
        assert_eq!(snapshot.active_docs, 1);
        assert_eq!(snapshot.warm_docs, 0);
        assert_eq!(snapshot.cold_tabs, 5);
        assert_eq!(snapshot.js_runtimes, 0);
        assert_eq!(snapshot.pending_scenes, 0);
        assert_eq!(snapshot.full_viewport_readbacks, 0);
        assert_eq!(snapshot.decoded_live_bytes, None);
        assert_eq!(snapshot.scene_live_bytes, None);
        assert_eq!(snapshot.stale_replies_dropped, 0);
        assert_eq!(snapshot.helper_processes, 0);
        assert_eq!(snapshot.helper_starts, 0);
        assert_eq!(snapshot.layouts, 0);
        assert_eq!(snapshot.frames, 0);
        assert_eq!(snapshot.paints, 0);
        assert_eq!(snapshot.timings, HtmlStageTimingsMs::default());
        assert_eq!(snapshot.activation_frame, None);
        assert_eq!(snapshot.longest_ui_task_ms, None);
        assert_eq!(snapshot.pools, None);

        assert_eq!(snapshot.live_docs(), 1);
        assert_eq!(snapshot.total_tabs(), 6);
    }

    #[test]
    fn full_snapshot_round_trips_all_fields() {
        let snapshot = HtmlMetricsSnapshot {
            scenario: "interactive-cycle".to_owned(),
            phase: "running".to_owned(),
            run: 3,
            sample_ms: 12_500,
            host_private_commit_bytes: Some(95_000_000),
            helper_private_commit_bytes: Some(18_500_000),
            private_working_set_bytes: Some(82_000_000),
            gpu_dedicated_bytes: Some(12_000_000),
            gpu_shared_bytes: Some(4_000_000),
            active_docs: 1,
            warm_docs: 1,
            cold_tabs: 4,
            js_runtimes: 1,
            pending_scenes: 1,
            full_viewport_readbacks: 0,
            decoded_live_bytes: Some(6_291_456),
            scene_live_bytes: Some(2_097_152),
            stale_replies_dropped: 7,
            helper_processes: 1,
            helper_starts: 2,
            layouts: 14,
            frames: 25,
            paints: 25,
            viewport_physical_px: Some([1920, 1080]),
            device_scale_milli: Some(1000),
            timings: HtmlStageTimingsMs {
                extract: Some(2),
                ..Default::default()
            },
            longest_ui_task_ms: Some(11),
            activation_frame: Some(24),
            pools: Some(HtmlPoolSnapshot {
                scratch_reserved_bytes: 4096,
                ..Default::default()
            }),
        };

        let encoded = snapshot
            .to_json_pretty()
            .expect("full snapshot should serialize to JSON");
        let decoded = HtmlMetricsSnapshot::from_json_str(&encoded)
            .expect("serialized full snapshot should deserialize");
        assert_eq!(decoded, snapshot);
        assert_eq!(decoded.live_docs(), 2);
        assert_eq!(decoded.total_tabs(), 6);
        assert_eq!(decoded.total_private_commit_bytes(), Some(113_500_000));

        let compact = snapshot
            .to_json_string()
            .expect("full snapshot should serialize to compact JSON");
        let from_compact = HtmlMetricsSnapshot::from_json_str(&compact)
            .expect("compact snapshot JSON should deserialize");
        assert_eq!(from_compact, snapshot);
    }

    #[test]
    fn new_initializes_metadata_and_keeps_byte_metrics_none() {
        let snapshot = HtmlMetricsSnapshot::new("six-static", "warmup", 2, 5_000);
        assert_eq!(snapshot.scenario, "six-static");
        assert_eq!(snapshot.phase, "warmup");
        assert_eq!(snapshot.run, 2);
        assert_eq!(snapshot.sample_ms, 5_000);
        assert_eq!(snapshot.host_private_commit_bytes, None);
        assert_eq!(snapshot.helper_private_commit_bytes, None);
        assert_eq!(snapshot.active_docs, 0);
        assert_eq!(snapshot.helper_processes, 0);
    }

    #[test]
    fn total_private_commit_bytes_respects_honest_null_semantics() {
        let empty = HtmlMetricsSnapshot::default();
        assert_eq!(empty.total_private_commit_bytes(), None);

        let host_only = HtmlMetricsSnapshot {
            host_private_commit_bytes: Some(64_000_000),
            helper_processes: 0,
            ..HtmlMetricsSnapshot::default()
        };
        assert_eq!(host_only.total_private_commit_bytes(), Some(64_000_000));

        let helper_unmeasured = HtmlMetricsSnapshot {
            host_private_commit_bytes: Some(64_000_000),
            helper_processes: 1,
            helper_private_commit_bytes: None,
            ..HtmlMetricsSnapshot::default()
        };
        assert_eq!(helper_unmeasured.total_private_commit_bytes(), None);

        let combined = HtmlMetricsSnapshot {
            host_private_commit_bytes: Some(64_000_000),
            helper_processes: 1,
            helper_private_commit_bytes: Some(16_000_000),
            ..HtmlMetricsSnapshot::default()
        };
        assert_eq!(combined.total_private_commit_bytes(), Some(80_000_000));

        let overflowing = HtmlMetricsSnapshot {
            host_private_commit_bytes: Some(u64::MAX),
            helper_processes: 1,
            helper_private_commit_bytes: Some(1),
            ..HtmlMetricsSnapshot::default()
        };
        assert_eq!(overflowing.total_private_commit_bytes(), None);
    }

    #[test]
    fn stage_timings_and_pool_metrics_round_trip() {
        let timings = HtmlStageTimingsMs {
            parse: Some(4),
            style_layout: Some(9),
            extract: Some(2),
            upload: None,
            paint: Some(1),
            first_visible: Some(16),
            ready_for_input: Some(18),
        };
        let encoded = serde_json::to_string(&timings).expect("stage timings should serialize");
        assert!(encoded.contains(r#""upload":null"#));
        let decoded: HtmlStageTimingsMs =
            serde_json::from_str(&encoded).expect("stage timings should deserialize");
        assert_eq!(decoded, timings);

        let pool = HtmlPoolMetrics {
            reserved_bytes: 4_194_304,
            used_bytes: 3_145_728,
            peak_bytes: 5_242_880,
            evictable_bytes: 1_048_576,
            active_refs: 3,
        };
        let pool_json = serde_json::to_string(&pool).expect("pool metrics should serialize");
        let decoded_pool: HtmlPoolMetrics =
            serde_json::from_str(&pool_json).expect("pool metrics should deserialize");
        assert_eq!(decoded_pool, pool);
    }
}

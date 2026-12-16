use crate::fingerprint::FingerprintInputs;
use serde::{Deserialize, Serialize};
use std::fmt;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchemaError {
    UnsupportedVersion { got: u32, supported: u32 },
}

impl fmt::Display for SchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SchemaError::UnsupportedVersion { got, supported } => {
                write!(f, "unsupported schema_version {got} (supported: {supported})")
            }
        }
    }
}

impl std::error::Error for SchemaError {}

/// Rejects any schema version other than [`SCHEMA_VERSION`].
pub fn check_version(v: u32) -> Result<(), SchemaError> {
    if v == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(SchemaError::UnsupportedVersion { got: v, supported: SCHEMA_VERSION })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    LowFps,
    Stalls,
    RestartStorm,
    Crash,
    SaveFailed,
    RepeatedFailure,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trigger {
    pub kind: TriggerKind,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuInfo {
    pub vendor: GpuVendor,
    pub name: String,
    pub driver_version: String,
    pub drives_display: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: f64,
    pub scale: f64,
    pub adapter_index: usize,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemInfo {
    pub os_build: String,
    pub cpu: String,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub displays: Vec<DisplayInfo>,
    pub hybrid: bool,
    pub encoder_detected: String,
    pub encoder_used: String,
    pub capture_source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HealthSample {
    /// Unix seconds.
    pub t: u64,
    pub target_fps: f64,
    pub actual_fps: f64,
    pub stalls: u32,
    pub ring_secs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipTiming {
    pub nominal_fps: f64,
    pub actual_fps: f64,
    pub frames: u64,
    pub span_s: f64,
    /// (gap in frame intervals, count); the last bucket (30) means "30 or more".
    pub gap_histogram: Vec<(u32, u64)>,
    pub largest_gaps_ms: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportManifest {
    pub schema_version: u32,
    pub report_local_id: String,
    pub install_id: String,
    pub app_version: String,
    pub git_sha: String,
    /// RFC 3339, UTC.
    pub created_at: String,
    pub trigger: Trigger,
    pub system: SystemInfo,
    pub settings: serde_json::Value,
    pub health: Vec<HealthSample>,
    pub clip_timing: Option<ClipTiming>,
    pub note: Option<String>,
    pub fingerprint_inputs: FingerprintInputs,
    /// Version of the consent text the user agreed to; absent from older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consent_version: Option<u32>,
}

impl ReportManifest {
    pub fn check_version(&self) -> Result<(), SchemaError> {
        check_version(self.schema_version)
    }
}

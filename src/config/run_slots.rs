//! Configuration types for machine-wide run slots and pre-run resource guards.

use std::fmt;
use std::path::PathBuf;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::schema::TimeoutValue;

const KIB: u128 = 1_024;
const MIB: u128 = 1_024 * KIB;
const GIB: u128 = 1_024 * MIB;
const TIB: u128 = 1_024 * GIB;
const KB: u128 = 1_000;
const MB: u128 = 1_000 * KB;
const GB: u128 = 1_000 * MB;
const TB: u128 = 1_000 * GB;

/// Configurable byte size for disk floor checks in YAML.
///
/// Accepts either an integer number of bytes or a human-readable size string
/// with SI (`B`, `K`/`KB`, `M`/`MB`, `G`/`GB`, `T`/`TB`) or IEC binary
/// (`KiB`, `MiB`, `GiB`, `TiB`) suffixes (case-insensitive).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum ByteSize {
    /// Exact size in bytes.
    Bytes(u64),
    /// Human-readable size string (for example `"10GiB"`, `"5GB"`, `"500MiB"`).
    Human(String),
}

impl ByteSize {
    /// Parse this value into a byte count.
    ///
    /// # Example
    ///
    /// ```
    /// use bivvy::config::ByteSize;
    ///
    /// assert_eq!(ByteSize::Human("2GiB".to_string()).parse_bytes().unwrap(), 2_147_483_648);
    /// assert_eq!(ByteSize::Bytes(4096).parse_bytes().unwrap(), 4096);
    /// ```
    pub fn parse_bytes(&self) -> Result<u64, String> {
        match self {
            Self::Bytes(bytes) => Ok(*bytes),
            Self::Human(raw) => parse_byte_size_str(raw),
        }
    }

    /// Format a byte count into a concise human-readable string using binary units.
    ///
    /// # Example
    ///
    /// ```
    /// use bivvy::config::ByteSize;
    ///
    /// assert_eq!(ByteSize::format_bytes(1_073_741_824), "1.0 GiB");
    /// assert_eq!(ByteSize::format_bytes(512), "512 B");
    /// ```
    pub fn format_bytes(bytes: u64) -> String {
        let b = bytes as f64;
        if bytes >= TIB as u64 {
            format!("{:.1} TiB", b / (TIB as f64))
        } else if bytes >= GIB as u64 {
            format!("{:.1} GiB", b / (GIB as f64))
        } else if bytes >= MIB as u64 {
            format!("{:.1} MiB", b / (MIB as f64))
        } else if bytes >= KIB as u64 {
            format!("{:.1} KiB", b / (KIB as f64))
        } else {
            format!("{bytes} B")
        }
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bytes(bytes) => write!(f, "{bytes}B"),
            Self::Human(raw) => f.write_str(raw),
        }
    }
}

fn parse_byte_size_str(raw: &str) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "empty byte size: expected a value like '10GiB', '5GB', '500MiB', or integer bytes"
                .to_string(),
        );
    }

    let split_idx = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    let num_part = trimmed[..split_idx].trim();
    let unit_part = trimmed[split_idx..].trim();

    if num_part.is_empty() || num_part == "." {
        return Err(format!(
            "invalid byte size '{raw}': expected a non-negative number followed by an optional unit (B, KiB, MiB, GiB, TiB, KB, MB, GB, TB)"
        ));
    }

    let multiplier: u128 = match unit_part.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" => KB,
        "kib" => KIB,
        "m" | "mb" => MB,
        "mib" => MIB,
        "g" | "gb" => GB,
        "gib" => GIB,
        "t" | "tb" => TB,
        "tib" => TIB,
        _ => {
            return Err(format!(
                "invalid byte size unit '{unit_part}' in '{raw}': expected B, KiB, MiB, GiB, TiB, KB, MB, GB, or TB"
            ));
        }
    };

    let mut dot_parts = num_part.split('.');
    let whole_str = dot_parts.next().unwrap_or("");
    let frac_str = dot_parts.next();
    if dot_parts.next().is_some() {
        return Err(format!(
            "invalid byte size '{raw}': multiple decimal points"
        ));
    }

    let whole: u128 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u128>()
            .map_err(|_| format!("byte size '{raw}' is too large"))?
    };

    let whole_bytes = whole
        .checked_mul(multiplier)
        .ok_or_else(|| format!("byte size '{raw}' is too large"))?;

    let frac_bytes = match frac_str {
        None | Some("") => 0u128,
        Some(frac) => {
            if !frac.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!("invalid byte size '{raw}'"));
            }
            let capped_len = frac.len().min(9);
            let frac_digits = &frac[..capped_len];
            let frac_val: u128 = frac_digits
                .parse()
                .map_err(|_| format!("invalid byte size '{raw}'"))?;
            let scale = 10u128.pow(capped_len as u32);
            frac_val
                .checked_mul(multiplier)
                .ok_or_else(|| format!("byte size '{raw}' is too large"))?
                / scale
        }
    };

    let total = whole_bytes
        .checked_add(frac_bytes)
        .ok_or_else(|| format!("byte size '{raw}' is too large"))?;

    u64::try_from(total).map_err(|_| format!("byte size '{raw}' exceeds maximum supported size"))
}

/// Keyword shorthand for a step's run-slot weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SlotWeightKeyword {
    /// Claim the entire configured machine-wide slot budget.
    #[serde(alias = "full")]
    All,
}

/// How many machine-wide run slots a step consumes while running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum SlotWeight {
    /// Fixed number of slots (`0` bypasses slot acquisition; values above the
    /// machine budget clamp to the budget).
    Units(u32),
    /// Keyword weight (`"all"` / `"full"` claims the entire configured budget).
    Keyword(SlotWeightKeyword),
}

impl SlotWeight {
    /// Resolve the effective slot count for a configured positive `budget`.
    ///
    /// # Example
    ///
    /// ```
    /// use bivvy::config::{SlotWeight, SlotWeightKeyword};
    ///
    /// assert_eq!(SlotWeight::Units(2).resolve_for_budget(4), 2);
    /// assert_eq!(SlotWeight::Units(8).resolve_for_budget(4), 4);
    /// assert_eq!(SlotWeight::Units(0).resolve_for_budget(4), 0);
    /// assert_eq!(SlotWeight::Keyword(SlotWeightKeyword::All).resolve_for_budget(4), 4);
    /// ```
    pub fn resolve_for_budget(self, budget: u32) -> u32 {
        match self {
            Self::Units(units) => units.min(budget),
            Self::Keyword(SlotWeightKeyword::All) => budget,
        }
    }
}

impl Default for SlotWeight {
    fn default() -> Self {
        Self::Units(1)
    }
}

impl fmt::Display for SlotWeight {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Units(units) => write!(f, "{units}"),
            Self::Keyword(SlotWeightKeyword::All) => f.write_str("all"),
        }
    }
}

/// Action taken when a pre-run disk floor or system load check does not pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ResourceLimitAction {
    /// Immediately refuse to start the step and report it as blocked.
    #[default]
    Refuse,
    /// Delay starting the step until the resource check passes or `wait_timeout` expires.
    #[serde(alias = "wait")]
    Delay,
}

impl ResourceLimitAction {
    fn is_default(&self) -> bool {
        matches!(self, Self::Refuse)
    }
}

/// Pre-run free disk space floor configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiskFloorConfig {
    /// Minimum free disk space required before starting a step.
    pub min_free: ByteSize,

    /// Optional filesystem path to inspect. Relative paths resolve from the
    /// project root; defaults to the project root when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,

    /// Whether to refuse immediately (`refuse`, default) or wait (`delay` / `wait`).
    #[serde(default, skip_serializing_if = "ResourceLimitAction::is_default")]
    pub action: ResourceLimitAction,
}

/// Pre-run system load average limit configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadLimitConfig {
    /// Maximum allowed 1-minute system load average before starting a step.
    pub max: f64,

    /// Whether to refuse immediately (`refuse`, default) or wait (`delay` / `wait`).
    #[serde(default, skip_serializing_if = "ResourceLimitAction::is_default")]
    pub action: ResourceLimitAction,
}

/// Machine-wide run slot budget and pre-run resource check settings.
///
/// Typically configured once in `~/.bivvy/config.yml` so all repositories and
/// agent processes on the machine share the same concurrency budget, and
/// optionally overridden in project or local configs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct RunSlotsSettings {
    /// Total slot budget shared across all `bivvy` processes under `~/.bivvy`.
    /// Omit (or set to `null`) to disable slot budgeting. Must be `>= 1` when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<u32>,

    /// Maximum duration to wait for run slots or delayed resource checks.
    /// Accepts whole seconds or duration strings (`"30s"`, `"5m"`, `"500ms"`).
    /// `0` / `"0s"` fails immediately without waiting; `"none"` / `"off"` /
    /// `"unlimited"` or omitting waits until available or cancelled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_timeout: Option<TimeoutValue>,

    /// Optional pre-run free disk space floor check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskFloorConfig>,

    /// Optional pre-run system load average check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<LoadLimitConfig>,
}

impl RunSlotsSettings {
    /// Return whether no run-slot budget or resource checks are configured.
    pub fn is_default(&self) -> bool {
        self.budget.is_none()
            && self.wait_timeout.is_none()
            && self.disk.is_none()
            && self.load.is_none()
    }

    /// Return whether any machine-wide slot budget or pre-run resource guard is active.
    pub fn is_active(&self) -> bool {
        self.budget.is_some() || self.disk.is_some() || self.load.is_some()
    }

    /// Validate all configured run-slot settings and return any error messages.
    pub fn validation_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();

        if self.budget == Some(0) {
            errors.push(
                "settings.run_slots.budget must be at least 1 (omit or set to null to disable)"
                    .to_string(),
            );
        }

        if let Some(ref wait_timeout) = self.wait_timeout {
            if let Err(err) = parse_wait_timeout(wait_timeout) {
                errors.push(format!(
                    "settings.run_slots.wait_timeout value '{wait_timeout}' is invalid: {err}"
                ));
            }
        }

        if let Some(ref disk) = self.disk {
            if let Err(err) = disk.min_free.parse_bytes() {
                errors.push(format!(
                    "settings.run_slots.disk.min_free value '{}' is invalid: {err}",
                    disk.min_free
                ));
            }
        }

        if let Some(ref load) = self.load {
            if !load.max.is_finite() || load.max <= 0.0 {
                errors.push(format!(
                    "settings.run_slots.load.max value '{}' is invalid: must be a positive finite number",
                    load.max
                ));
            }
        }

        errors
    }
}

/// Parse a `wait_timeout` setting into an optional wait deadline duration.
///
/// Unlike step execution timeouts, `0` / `"0"` / `"0s"` / `"0ms"` returns
/// `Ok(Some(Duration::ZERO))` (try once without waiting), while `"none"` /
/// `"off"` / `"unlimited"` returns `Ok(None)` (wait until available or
/// cancelled).
pub fn parse_wait_timeout(value: &TimeoutValue) -> Result<Option<Duration>, String> {
    match value {
        TimeoutValue::Seconds(0) => Ok(Some(Duration::ZERO)),
        TimeoutValue::Seconds(secs) => Ok(Some(Duration::from_secs(*secs))),
        TimeoutValue::Duration(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(
                    "empty wait_timeout string: expected a duration like '30s', '5m', '500ms', '0', or 'none'"
                        .to_string(),
                );
            }
            let lower = trimmed.to_ascii_lowercase();
            if matches!(lower.as_str(), "none" | "off" | "unlimited") {
                return Ok(None);
            }
            if matches!(lower.as_str(), "0" | "0ms" | "0s" | "0m" | "0h" | "0d") {
                return Ok(Some(Duration::ZERO));
            }
            match value.parse_duration()? {
                Some(duration) => Ok(Some(duration)),
                None => Ok(Some(Duration::ZERO)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_size_parses_integer_si_and_iec_units() {
        assert_eq!(ByteSize::Bytes(0).parse_bytes().unwrap(), 0);
        assert_eq!(ByteSize::Bytes(4096).parse_bytes().unwrap(), 4096);
        assert_eq!(ByteSize::Human("512".into()).parse_bytes().unwrap(), 512);
        assert_eq!(ByteSize::Human("512B".into()).parse_bytes().unwrap(), 512);
        assert_eq!(ByteSize::Human("1KB".into()).parse_bytes().unwrap(), 1_000);
        assert_eq!(ByteSize::Human("1KiB".into()).parse_bytes().unwrap(), 1_024);
        assert_eq!(
            ByteSize::Human("10MB".into()).parse_bytes().unwrap(),
            10_000_000
        );
        assert_eq!(
            ByteSize::Human("10MiB".into()).parse_bytes().unwrap(),
            10_485_760
        );
        assert_eq!(
            ByteSize::Human("2GB".into()).parse_bytes().unwrap(),
            2_000_000_000
        );
        assert_eq!(
            ByteSize::Human("2GiB".into()).parse_bytes().unwrap(),
            2_147_483_648
        );
        assert_eq!(
            ByteSize::Human("1.5GiB".into()).parse_bytes().unwrap(),
            1_610_612_736
        );
        assert_eq!(
            ByteSize::Human("1TiB".into()).parse_bytes().unwrap(),
            1_099_511_627_776
        );
        assert_eq!(
            ByteSize::Human(" 2.5 gb ".into()).parse_bytes().unwrap(),
            2_500_000_000
        );
    }

    #[test]
    fn byte_size_rejects_invalid_strings() {
        for bad in ["", "   ", "-5GiB", "10XB", "GiB", "1.2.3GiB", "abc"] {
            assert!(
                ByteSize::Human(bad.into()).parse_bytes().is_err(),
                "expected '{bad}' to fail parsing"
            );
        }
    }

    #[test]
    fn byte_size_formats_human_units() {
        assert_eq!(ByteSize::format_bytes(500), "500 B");
        assert_eq!(ByteSize::format_bytes(1_024), "1.0 KiB");
        assert_eq!(ByteSize::format_bytes(1_572_864), "1.5 MiB");
        assert_eq!(ByteSize::format_bytes(10_737_418_240), "10.0 GiB");
        assert_eq!(ByteSize::format_bytes(2_199_023_255_552), "2.0 TiB");
    }

    #[test]
    fn wait_timeout_distinguishes_zero_unlimited_and_positive() {
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Seconds(0)).unwrap(),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Duration("0s".into())).unwrap(),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Duration("0".into())).unwrap(),
            Some(Duration::ZERO)
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Duration("none".into())).unwrap(),
            None
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Duration("unlimited".into())).unwrap(),
            None
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Duration("250ms".into())).unwrap(),
            Some(Duration::from_millis(250))
        );
        assert_eq!(
            parse_wait_timeout(&TimeoutValue::Seconds(30)).unwrap(),
            Some(Duration::from_secs(30))
        );
        assert!(parse_wait_timeout(&TimeoutValue::Duration("".into())).is_err());
        assert!(parse_wait_timeout(&TimeoutValue::Duration("bogus".into())).is_err());
    }

    #[test]
    fn slot_weight_deserializes_units_and_keywords() {
        let units: SlotWeight = serde_yaml::from_str("4").unwrap();
        assert_eq!(units, SlotWeight::Units(4));
        assert_eq!(units.resolve_for_budget(4), 4);
        assert_eq!(units.resolve_for_budget(2), 2);

        let all: SlotWeight = serde_yaml::from_str("all").unwrap();
        assert_eq!(all, SlotWeight::Keyword(SlotWeightKeyword::All));
        assert_eq!(all.resolve_for_budget(6), 6);

        let full: SlotWeight = serde_yaml::from_str("full").unwrap();
        assert_eq!(full, SlotWeight::Keyword(SlotWeightKeyword::All));

        let zero: SlotWeight = serde_yaml::from_str("0").unwrap();
        assert_eq!(zero.resolve_for_budget(4), 0);
    }

    #[test]
    fn resource_limit_action_accepts_refuse_delay_and_wait_alias() {
        assert_eq!(
            serde_yaml::from_str::<ResourceLimitAction>("refuse").unwrap(),
            ResourceLimitAction::Refuse
        );
        assert_eq!(
            serde_yaml::from_str::<ResourceLimitAction>("delay").unwrap(),
            ResourceLimitAction::Delay
        );
        assert_eq!(
            serde_yaml::from_str::<ResourceLimitAction>("wait").unwrap(),
            ResourceLimitAction::Delay
        );
    }

    #[test]
    fn run_slots_settings_validates_all_invalid_fields() {
        let invalid = RunSlotsSettings {
            budget: Some(0),
            wait_timeout: Some(TimeoutValue::Duration("nope".into())),
            disk: Some(DiskFloorConfig {
                min_free: ByteSize::Human("bad".into()),
                path: None,
                action: ResourceLimitAction::Refuse,
            }),
            load: Some(LoadLimitConfig {
                max: -1.0,
                action: ResourceLimitAction::Delay,
            }),
        };
        let errors = invalid.validation_errors();
        assert_eq!(errors.len(), 4);
        assert!(errors.iter().any(|e| e.contains("budget")));
        assert!(errors.iter().any(|e| e.contains("wait_timeout")));
        assert!(errors.iter().any(|e| e.contains("min_free")));
        assert!(errors.iter().any(|e| e.contains("load.max")));
    }

    #[test]
    fn run_slots_settings_rejects_nan_and_infinite_load_max() {
        for bad in [0.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let cfg = RunSlotsSettings {
                load: Some(LoadLimitConfig {
                    max: bad,
                    action: ResourceLimitAction::Refuse,
                }),
                ..Default::default()
            };
            assert_eq!(cfg.validation_errors().len(), 1);
        }
    }
}

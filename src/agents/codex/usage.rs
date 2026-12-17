use serde_json::Value;
use std::{
    fmt::Write as _,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub(super) struct ContextUsage {
    used: u64,
    window: Option<u64>,
}

impl ContextUsage {
    pub(super) fn read(usage: &Value) -> Option<Self> {
        Some(Self {
            used: usage["last"]["totalTokens"].as_u64()?,
            window: usage["modelContextWindow"]
                .as_u64()
                .filter(|size| *size > 0),
        })
    }
}

pub(super) fn append_status(
    text: &mut String,
    context: Option<ContextUsage>,
    limits: Option<&Value>,
) {
    text.push_str("\n\nContext · ");
    match context {
        Some(ContextUsage {
            used,
            window: Some(window),
        }) => {
            let left = 100.0 * (window.saturating_sub(used) as f64 / window as f64);
            let _ = write!(text, "{left:.0}% left ({used} / {window} tokens)");
        }
        Some(ContextUsage { used, window: None }) => {
            let _ = write!(text, "{used} tokens used");
        }
        None => text.push_str("Usage unavailable"),
    }

    let Some(limits) = limits else {
        text.push_str("\nUsage limits · Could not refresh from Codex");
        return;
    };
    let snapshot = limits["rateLimitsByLimitId"]["codex"]
        .as_object()
        .or_else(|| limits["rateLimits"].as_object());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut shown = false;
    for (key, fallback) in [
        ("primary", "Primary limit"),
        ("secondary", "Secondary limit"),
    ] {
        let Some(window) = snapshot.and_then(|snapshot| snapshot.get(key)) else {
            continue;
        };
        let Some(used) = window["usedPercent"].as_f64() else {
            continue;
        };
        let label = match window["windowDurationMins"].as_u64() {
            Some(300) => "5-hour limit".into(),
            Some(10_080) => "Weekly limit".into(),
            Some(minutes) if minutes > 0 => format!("{minutes}-minute limit"),
            _ => fallback.into(),
        };
        let left = (100.0 - used).clamp(0.0, 100.0);
        let _ = write!(text, "\n{label} · {left:.0}% left");
        if let Some(reset) = window["resetsAt"].as_u64() {
            append_reset(text, reset.saturating_sub(now).div_ceil(60));
        }
        shown = true;
    }
    if !shown {
        text.push_str("\nUsage limits · Codex returned no quota windows");
    }
}

fn append_reset(text: &mut String, minutes: u64) {
    let hours = minutes / 60;
    let days = hours / 24;
    let _ = match minutes {
        0 => write!(text, " · Reset due"),
        1..60 => write!(text, " · Resets in {minutes}m"),
        60..1_440 => write!(text, " · Resets in {hours}h {}m", minutes % 60),
        _ => write!(text, " · Resets in {days}d {}h", hours % 24),
    };
}

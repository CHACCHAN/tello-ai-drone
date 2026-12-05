//! Linux など（開発用）: GPU は確かめず、推論なしで動く。

use super::{MB, Machine};

pub fn probe() -> Result<Machine, Vec<String>> {
    // /proc/meminfo の「MemTotal:  16314612 kB」
    let system_memory_mb = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| {
            let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .map_or(0, |kb| kb * 1024 / MB);
    Ok(Machine {
        os_build: 0,
        os: format!("{}（開発用。推論なし）", std::env::consts::OS),
        system_memory_mb,
        gpus: Vec::new(),
        gpu: None,
    })
}

pub fn enable_console_colors() -> bool {
    true
}

pub fn pause_if_own_console() {}

/// Linux の文は UTF-8 だけ。
pub fn decode_legacy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

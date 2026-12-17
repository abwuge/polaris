//! Lightweight, zero-heavy-dependency host telemetry sensors.
//!
//! Strictly gated on `host_telemetry_enabled == true`. Provides objective facts
//! plus a single mechanical critical-battery safeguard (<5% while unplugged).

use chrono::{Datelike, Local, Timelike, Utc};
use polaris_core::HostTelemetrySample;

/// Mechanical safety guardrail: only triggers on imminent power loss (<5% unplugged).
/// Never requires AC power or zero foreground tasks.
pub fn is_critical_battery(sample: &HostTelemetrySample) -> bool {
    sample.battery_pct.is_some_and(|pct| pct < 5) && sample.on_ac_power == Some(false)
}

/// Sample host telemetry only when explicitly opted in by the user.
pub async fn sample_host_telemetry_if_enabled(
    host_telemetry_enabled: bool,
    active_tasks: u32,
) -> Option<HostTelemetrySample> {
    if !host_telemetry_enabled {
        return None;
    }
    Some(sample_host_telemetry(active_tasks).await)
}

/// Collect a best-effort objective host telemetry snapshot on the current platform.
/// Callers MUST gate this behind `settings.autonomous.host_telemetry_enabled == true`.
pub async fn sample_host_telemetry(active_tasks: u32) -> HostTelemetrySample {
    let now_utc = Utc::now();
    let now_local = Local::now();
    let weekday = now_local.weekday().num_days_from_monday() as u8;
    let hour = now_local.hour() as u8;

    let raw = tokio::task::spawn_blocking(collect_platform_metrics)
        .await
        .unwrap_or_default();

    HostTelemetrySample {
        sampled_at: now_utc,
        weekday,
        hour,
        battery_pct: raw.battery_pct,
        on_ac_power: raw.on_ac_power,
        cpu_load_1m: raw.cpu_load_1m,
        memory_used_pct: raw.memory_used_pct,
        user_idle_secs: raw.user_idle_secs,
        active_tasks,
    }
}

#[derive(Default)]
struct RawHostMetrics {
    battery_pct: Option<u8>,
    on_ac_power: Option<bool>,
    cpu_load_1m: Option<f32>,
    memory_used_pct: Option<u8>,
    user_idle_secs: Option<u64>,
}

#[cfg(target_os = "macos")]
fn collect_platform_metrics() -> RawHostMetrics {
    let (battery_pct, on_ac_power) = run_stdout("pmset", &["-g", "batt"])
        .map(|out| parse_macos_pmset(&out))
        .unwrap_or((None, None));
    let cpu_load_1m = run_stdout("sysctl", &["-n", "vm.loadavg"])
        .and_then(|out| parse_macos_loadavg(&out));
    let memory_used_pct = match (
        run_stdout("vm_stat", &[]),
        run_stdout("sysctl", &["-n", "hw.memsize"]),
    ) {
        (Some(vm), Some(mem)) => parse_macos_memory(&vm, &mem),
        _ => None,
    };
    let user_idle_secs = run_stdout("ioreg", &["-c", "IOHIDSystem", "-d", "4"])
        .and_then(|out| parse_macos_hid_idle_secs(&out));
    RawHostMetrics {
        battery_pct,
        on_ac_power,
        cpu_load_1m,
        memory_used_pct,
        user_idle_secs,
    }
}

#[cfg(target_os = "linux")]
fn collect_platform_metrics() -> RawHostMetrics {
    let (battery_pct, on_ac_power) = read_linux_power_supply(std::path::Path::new("/sys/class/power_supply"));
    let cpu_load_1m = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| parse_linux_loadavg(&s));
    let memory_used_pct = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|s| parse_linux_meminfo(&s));
    RawHostMetrics {
        battery_pct,
        on_ac_power,
        cpu_load_1m,
        memory_used_pct,
        user_idle_secs: None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn collect_platform_metrics() -> RawHostMetrics {
    RawHostMetrics::default()
}

#[cfg(target_os = "macos")]
fn run_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// Parse macOS `pmset -g batt` output into `(battery_pct, on_ac_power)`.
pub fn parse_macos_pmset(output: &str) -> (Option<u8>, Option<bool>) {
    let on_ac_power = if output.contains("AC Power") {
        Some(true)
    } else if output.contains("Battery Power") {
        Some(false)
    } else {
        None
    };

    let battery_pct = output.lines().find_map(|line| {
        let pct_idx = line.find('%')?;
        let prefix = &line[..pct_idx];
        let digits: String = prefix
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if digits.is_empty() {
            return None;
        }
        digits.parse::<u8>().ok().map(|v| v.min(100))
    });

    (battery_pct, on_ac_power)
}

/// Parse macOS `sysctl -n vm.loadavg` output like `{ 1.82 1.94 2.05 }`.
pub fn parse_macos_loadavg(output: &str) -> Option<f32> {
    let trimmed = output.trim().trim_start_matches('{').trim_end_matches('}');
    let first = trimmed.split_whitespace().next()?;
    let val = first.parse::<f32>().ok()?;
    val.is_finite().then_some(val.max(0.0))
}

/// Parse macOS `vm_stat` and `sysctl -n hw.memsize` outputs into memory used percent (0..=100).
pub fn parse_macos_memory(vm_stat_output: &str, memsize_output: &str) -> Option<u8> {
    let total_bytes = memsize_output.trim().parse::<u64>().ok()?;
    if total_bytes == 0 {
        return None;
    }
    let mut page_size: u64 = 4096;
    if let Some(first_line) = vm_stat_output.lines().next() {
        if let Some(start) = first_line.find("page size of ") {
            let rest = &first_line[start + "page size of ".len()..];
            if let Some(num) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok()) {
                if num > 0 {
                    page_size = num;
                }
            }
        }
    }

    let mut active: Option<u64> = None;
    let mut wired: Option<u64> = None;
    let mut compressor: Option<u64> = None;
    for line in vm_stat_output.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let count = val.trim().trim_end_matches('.').parse::<u64>().ok();
        match key.trim() {
            "Pages active" => active = count,
            "Pages wired down" => wired = count,
            "Pages occupied by compressor" => compressor = count,
            _ => {}
        }
    }
    if active.is_none() && wired.is_none() && compressor.is_none() {
        return None;
    }
    let used_pages = active
        .unwrap_or(0)
        .saturating_add(wired.unwrap_or(0))
        .saturating_add(compressor.unwrap_or(0));
    let used_bytes = used_pages.saturating_mul(page_size);
    let pct = ((used_bytes as f64 / total_bytes as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    Some(pct)
}

/// Parse macOS `ioreg -c IOHIDSystem` output for `HIDIdleTime` (nanoseconds -> seconds).
pub fn parse_macos_hid_idle_secs(ioreg_output: &str) -> Option<u64> {
    for line in ioreg_output.lines() {
        if !line.contains("HIDIdleTime") {
            continue;
        }
        let Some((_, rhs)) = line.split_once('=') else {
            continue;
        };
        if let Ok(nanos) = rhs.trim().parse::<u64>() {
            return Some(nanos / 1_000_000_000);
        }
    }
    None
}

/// Parse Linux `/proc/loadavg` output into 1-minute load average.
pub fn parse_linux_loadavg(content: &str) -> Option<f32> {
    let first = content.split_whitespace().next()?;
    let val = first.parse::<f32>().ok()?;
    val.is_finite().then_some(val.max(0.0))
}

/// Parse Linux `/proc/meminfo` output into memory used percent (0..=100).
pub fn parse_linux_meminfo(content: &str) -> Option<u8> {
    let mut mem_total: Option<u64> = None;
    let mut mem_available: Option<u64> = None;
    let mut mem_free: Option<u64> = None;
    let mut buffers: Option<u64> = None;
    let mut cached: Option<u64> = None;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let kb = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok());
        match key.trim() {
            "MemTotal" => mem_total = kb,
            "MemAvailable" => mem_available = kb,
            "MemFree" => mem_free = kb,
            "Buffers" => buffers = kb,
            "Cached" => cached = kb,
            _ => {}
        }
    }
    let total = mem_total?;
    if total == 0 {
        return None;
    }
    let avail = mem_available.or_else(|| {
        Some(
            mem_free?
                .saturating_add(buffers.unwrap_or(0))
                .saturating_add(cached.unwrap_or(0)),
        )
    })?;
    let used = total.saturating_sub(avail);
    let pct = ((used as f64 / total as f64) * 100.0)
        .round()
        .clamp(0.0, 100.0) as u8;
    Some(pct)
}

/// Read Linux `/sys/class/power_supply` directory into `(battery_pct, on_ac_power)`.
pub fn read_linux_power_supply(root: &std::path::Path) -> (Option<u8>, Option<bool>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return (None, None);
    };
    let mut battery_pct: Option<u8> = None;
    let mut on_ac_power: Option<bool> = None;

    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type"))
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if kind == "battery" {
            if battery_pct.is_none() {
                battery_pct = std::fs::read_to_string(path.join("capacity"))
                    .ok()
                    .and_then(|s| s.trim().parse::<u8>().ok())
                    .map(|v| v.min(100));
            }
            if on_ac_power.is_none() {
                if let Ok(status) = std::fs::read_to_string(path.join("status")) {
                    match status.trim().to_ascii_lowercase().as_str() {
                        "charging" | "full" => on_ac_power = Some(true),
                        "discharging" => on_ac_power = Some(false),
                        _ => {}
                    }
                }
            }
        } else if matches!(kind.as_str(), "mains" | "usb") {
            if let Ok(online) = std::fs::read_to_string(path.join("online")) {
                match online.trim() {
                    "1" => on_ac_power = Some(true),
                    "0" if on_ac_power.is_none() => on_ac_power = Some(false),
                    _ => {}
                }
            }
        }
    }
    (battery_pct, on_ac_power)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn telemetry_is_strictly_gated_when_disabled() {
        assert!(sample_host_telemetry_if_enabled(false, 2).await.is_none());
    }

    #[test]
    fn critical_battery_guard_only_triggers_below_five_percent_unplugged() {
        let sample = |battery_pct, on_ac_power| HostTelemetrySample {
            sampled_at: Utc::now(),
            weekday: 3,
            hour: 21,
            battery_pct,
            on_ac_power,
            cpu_load_1m: Some(1.0),
            memory_used_pct: Some(50),
            user_idle_secs: Some(30),
            active_tasks: 2,
        };
        assert!(is_critical_battery(&sample(Some(4), Some(false))));
        assert!(is_critical_battery(&sample(Some(0), Some(false))));
        assert!(!is_critical_battery(&sample(Some(5), Some(false))));
        assert!(!is_critical_battery(&sample(Some(4), Some(true))));
        assert!(!is_critical_battery(&sample(Some(35), Some(false))));
        assert!(!is_critical_battery(&sample(None, Some(false))));
        assert!(!is_critical_battery(&sample(Some(3), None)));
    }

    #[test]
    fn parses_macos_sensor_outputs() {
        let pmset_ac = "Now drawing from 'AC Power'\n -InternalBattery-0 (id=12345)\t87%; charging; 0:45 remaining present: true\n";
        assert_eq!(parse_macos_pmset(pmset_ac), (Some(87), Some(true)));

        let pmset_batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=12345)\t14%; discharging; 1:10 remaining present: true\n";
        assert_eq!(parse_macos_pmset(pmset_batt), (Some(14), Some(false)));

        assert_eq!(parse_macos_loadavg("{ 2.45 1.80 1.60 }\n"), Some(2.45));

        let vm_stat = "\
Mach Virtual Memory Statistics: (page size of 16384 bytes)
Pages free:                               10000.
Pages active:                            200000.
Pages inactive:                          100000.
Pages wired down:                        100000.
Pages occupied by compressor:            100000.
";
        // 400_000 * 16384 = 6_553_600_000 bytes; out of 13_107_200_000 = 50%
        assert_eq!(parse_macos_memory(vm_stat, "13107200000\n"), Some(50));

        let ioreg = "  |   \"HIDIdleTime\" = 45000000000\n";
        assert_eq!(parse_macos_hid_idle_secs(ioreg), Some(45));
    }

    #[test]
    fn parses_linux_sensor_outputs() {
        assert_eq!(parse_linux_loadavg("0.75 0.60 0.55 1/412 12345\n"), Some(0.75));
        let meminfo = "\
MemTotal:       16000000 kB
MemFree:         2000000 kB
MemAvailable:    4000000 kB
Buffers:          500000 kB
Cached:          1500000 kB
";
        assert_eq!(parse_linux_meminfo(meminfo), Some(75));

        let dir = tempfile::tempdir().unwrap();
        let bat = dir.path().join("BAT0");
        let ac = dir.path().join("AC");
        std::fs::create_dir_all(&bat).unwrap();
        std::fs::create_dir_all(&ac).unwrap();
        std::fs::write(bat.join("type"), "Battery\n").unwrap();
        std::fs::write(bat.join("capacity"), "62\n").unwrap();
        std::fs::write(bat.join("status"), "Discharging\n").unwrap();
        std::fs::write(ac.join("type"), "Mains\n").unwrap();
        std::fs::write(ac.join("online"), "0\n").unwrap();
        assert_eq!(read_linux_power_supply(dir.path()), (Some(62), Some(false)));
    }
}

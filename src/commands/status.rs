//! `powerlog status`: read-only, works without administrator rights.

use std::path::Path;

use crate::service::engine::{PRESSES, SERVICE, UNKNOWN};
use crate::inventory::{action_name, power_button_setting, Setting};
use crate::service::journal::{lines, value};
use crate::service::press;
use crate::service::{state, State, INSTALLED};
use crate::win::{data_dir, windows_build};
use crate::etw;

/// What the service log says about the time since the last start.
#[derive(Debug, Default, PartialEq)]
struct Summary {
    session: bool,
    last_error: Option<String>,
    filter_ineffective: bool,
    write_error: bool,
    /// Lost events and buffers since the last start / in the whole log.
    lost: [u64; 2],
    lost_total: [u64; 2],
}

fn summarize(log: &[String]) -> Summary {
    let mut s = Summary::default();
    for l in log {
        let n = |k| value(l, k).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        match value(l, "event").unwrap_or_default() {
            "SERVICE_STARTED" => {
                s = Summary { lost_total: s.lost_total, ..Summary::default() };
            }
            "SESSION_STARTED" | "SESSION_REBUILT" => {
                s.session = true;
                s.last_error = None;
            }
            "SESSION_FAILED" | "SESSION_ENDED" => {
                s.session = false;
                s.last_error = value(l, "error").filter(|e| !e.is_empty()).map(str::to_string);
            }
            "SERVICE_STOPPED" => s.session = false,
            "FILTER_INEFFECTIVE" => s.filter_ineffective = true,
            "WRITE_ERROR" => s.write_error = true,
            "WRITE_RECOVERED" => s.write_error = false,
            "EVENTS_LOST" => {
                // Windows' own notes describe the same losses; they count only on their own.
                let (mut e, b) = (n("events"), n("buffers"));
                if e == 0 && b == 0 {
                    e = n("notes");
                }
                for t in [&mut s.lost, &mut s.lost_total] {
                    t[0] += e;
                    t[1] += b;
                }
            }
            _ => {}
        }
    }
    s
}

pub fn run() -> i32 {
    let dir = match data_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 1;
        }
    };
    let warnings = show(&dir);
    if warnings.is_empty() {
        println!("\nNo warnings.");
        return 0;
    }
    println!("\nWARNINGS");
    for w in &warnings {
        println!("  ! {w}");
    }
    1
}

fn row(name: &str, value: impl std::fmt::Display) {
    println!("  {name:<18} {value}");
}

fn show(dir: &Path) -> Vec<String> {
    let mut warn: Vec<String> = Vec::new();
    println!("PowerLog status\n");

    let mut read = |f: &str| {
        lines(&dir.join(f)).unwrap_or_else(|e| {
            warn.push(format!("{f} is not readable: {e}"));
            Vec::new()
        })
    };
    let (presses, unknown, log) = (read(PRESSES), read(UNKNOWN), read(SERVICE));
    let sum = summarize(&log);

    let service = state();
    let running = matches!(service, Ok(State::Running(_)));
    match service {
        Ok(State::Running(pid)) => row("Service", format!("running (process {pid})")),
        Ok(State::Missing) => {
            row("Service", "not installed");
            warn.push("The service is not installed. Presses are not logged.".into());
        }
        Ok(State::Other(s)) => {
            row("Service", s);
            warn.push(format!("The service is not running ({s}). Presses are not logged."));
        }
        Err(e) => {
            row("Service", "unknown");
            warn.push(format!("Cannot query the service: {e}"));
        }
    }

    // Both must agree: Windows knows the session, and the service says it is listening to it.
    let session = match etw::exists(&etw::SERVICE) {
        Ok(true) if sum.session => "active".to_string(),
        Ok(true) => "exists, but PowerLog is not listening".into(),
        Ok(false) => "not active".into(),
        Err(e) => format!("unknown (error {e})"),
    };
    if running && session != "active" {
        let why = sum.last_error.as_deref().map(|e| format!(" Last error: {e}")).unwrap_or_default();
        warn.push(format!("ETW session: {session}. Presses are not detected right now.{why}"));
    }
    row("ETW session", session);

    match presses.iter().rev().find(|l| l.ends_with('}')) {
        Some(l) => row(
            "Last press",
            format!("{}  (no. {})", value(l, "time").unwrap_or("?"), value(l, "nr").unwrap_or("?")),
        ),
        None => row("Last press", "none logged yet"),
    }
    row("Unknown events", format!("{} (ID 555 with other values)", unknown.len()));
    let count = |l: [u64; 2]| format!("{} events, {} buffers", l[0], l[1]);
    row(
        "Lost events",
        format!("{} since service start; {} in total", count(sum.lost), count(sum.lost_total)),
    );
    if sum.lost != [0, 0] {
        warn.push("Events were lost since the service started. Presses may be missing.".into());
    }
    if sum.filter_ineffective {
        warn.push("The ETW filter for ID 555 has no effect. PowerLog sorts the events itself but needs more CPU time.".into());
    }
    if sum.write_error {
        warn.push(format!("Writing to the log failed, see {SERVICE}."));
    }

    let build = windows_build();
    let installed = lines(&dir.join(INSTALLED)).unwrap_or_default();
    let before = installed.first().and_then(|l| value(l, "windows_build"));
    row(
        "Windows build",
        format!("{} (at installation: {})", build.as_deref().unwrap_or("unknown"), before.unwrap_or("-")),
    );
    if let (Some(b), Some(now)) = (before, build.as_deref()) {
        if b != now {
            warn.push(format!(
                "Windows build changed since installation: {b} -> {now}. Please test the button again, then run \"install\" again."
            ));
        }
    } else if running {
        warn.push("Cannot compare the Windows build.".into());
    }

    let set = power_button_setting();
    row("Power button", action_name(set.active()));
    let tested = |v: Option<u32>| v.is_some_and(|v| press::tested(v, build.as_deref()));
    if !tested(set.active()) {
        warn.push(format!(
            "The power button is set to \"{}\". PowerLog is not tested with that; presses may not be counted. \"Do nothing\" and \"Shut down\" work.",
            action_name(set.active())
        ));
    } else if Setting::has_battery() && !tested(set.dc) {
        warn.push(format!(
            "On battery the power button is set to \"{}\". PowerLog is not tested with that.",
            action_name(set.dc)
        ));
    }
    println!("\n  Logs: {}", dir.display());
    warn
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| format!("{{\"time\":\"x\",\"event\":{s}}}")).collect()
    }

    #[test]
    fn session_state_follows_the_log() {
        let mut l = log(&["\"SERVICE_STARTED\"", "\"SESSION_STARTED\""]);
        assert!(summarize(&l).session);
        l.extend(log(&["\"SESSION_ENDED\",\"code\":0,\"error\":\"\"", "\"SESSION_FAILED\",\"error\":\"broken\""]));
        let s = summarize(&l);
        assert!(!s.session);
        assert_eq!(s.last_error.as_deref(), Some("broken"));
        l.extend(log(&["\"SESSION_REBUILT\""]));
        assert_eq!(summarize(&l), Summary { session: true, ..Summary::default() });
        l.extend(log(&["\"SERVICE_STOPPED\""]));
        assert!(!summarize(&l).session);
    }

    #[test]
    fn tested_settings_depend_on_the_windows_version() {
        let all = |b| (0..5).filter(|s| press::tested(*s, b)).collect::<Vec<_>>();
        assert_eq!(all(Some("19045.3803")), [0, 1, 3, 4]);
        assert_eq!(all(Some("26300.10251")), [0, 3]);
        assert_eq!(all(None), [0, 3]);
    }

    #[test]
    fn losses_are_summed_since_start_and_in_total() {
        let l = log(&[
            "\"SERVICE_STARTED\"",
            "\"EVENTS_LOST\",\"events\":3,\"buffers\":1,\"notes\":1",
            "\"SERVICE_STARTED\"",
            "\"EVENTS_LOST\",\"events\":0,\"buffers\":0,\"notes\":2",
        ]);
        let s = summarize(&l);
        assert_eq!((s.lost, s.lost_total), ([2, 0], [5, 1]));
    }
}

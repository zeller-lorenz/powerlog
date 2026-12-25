//! `powerlog status`: read-only, works without administrator rights.

use std::path::Path;

use crate::engine::{PRESSES, SERVICE, UNKNOWN};
use crate::inventory::{action_name, power_button_setting, Setting};
use crate::journal::{lines, value};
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
            eprintln!("FEHLER: {e}");
            return 1;
        }
    };
    let warnings = show(&dir);
    if warnings.is_empty() {
        println!("\nKeine Warnungen.");
        return 0;
    }
    println!("\nWARNUNGEN");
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
    println!("PowerLog Status\n");

    let mut read = |f: &str| {
        lines(&dir.join(f)).unwrap_or_else(|e| {
            warn.push(format!("{f} ist nicht lesbar: {e}"));
            Vec::new()
        })
    };
    let (presses, unknown, log) = (read(PRESSES), read(UNKNOWN), read(SERVICE));
    let sum = summarize(&log);

    let service = state();
    let running = matches!(service, Ok(State::Running(_)));
    match service {
        Ok(State::Running(pid)) => row("Dienst", format!("läuft (Prozess {pid})")),
        Ok(State::Missing) => {
            row("Dienst", "nicht installiert");
            warn.push("Der Dienst ist nicht installiert. Drücke werden nicht protokolliert.".into());
        }
        Ok(State::Other(s)) => {
            row("Dienst", s);
            warn.push(format!("Der Dienst läuft nicht ({s}). Drücke werden nicht protokolliert."));
        }
        Err(e) => {
            row("Dienst", "unbekannt");
            warn.push(format!("Dienststatus nicht abfragbar: {e}"));
        }
    }

    // Both must agree: Windows knows the session, and the service says it is listening to it.
    let session = match etw::exists(&etw::SERVICE) {
        Ok(true) if sum.session => "aktiv".to_string(),
        Ok(true) => "vorhanden, aber PowerLog hört nicht zu".into(),
        Ok(false) => "nicht aktiv".into(),
        Err(e) => format!("unbekannt (Fehler {e})"),
    };
    if running && session != "aktiv" {
        let why = sum.last_error.as_deref().map(|e| format!(" Letzter Fehler: {e}")).unwrap_or_default();
        warn.push(format!("ETW-Sitzung: {session}. Drücke werden gerade nicht erkannt.{why}"));
    }
    row("ETW-Sitzung", session);

    match presses.iter().rev().find(|l| l.ends_with('}')) {
        Some(l) => row(
            "Letzter Druck",
            format!("{}  (Nr. {})", value(l, "time").unwrap_or("?"), value(l, "nr").unwrap_or("?")),
        ),
        None => row("Letzter Druck", "noch keiner protokolliert"),
    }
    row("Unbekannte Events", format!("{} (ID 555 mit anderen Werten)", unknown.len()));
    let count = |l: [u64; 2]| format!("{} Events, {} Puffer", l[0], l[1]);
    row(
        "Verlorene Events",
        format!("{} seit Dienststart; {} insgesamt", count(sum.lost), count(sum.lost_total)),
    );
    if sum.lost != [0, 0] {
        warn.push("Seit dem Dienststart gingen Events verloren. Es können Drücke fehlen.".into());
    }
    if sum.filter_ineffective {
        warn.push("Der ETW-Filter auf ID 555 greift nicht. PowerLog sortiert selbst aus, braucht aber mehr Leistung.".into());
    }
    if sum.write_error {
        warn.push(format!("Schreiben ins Protokoll ist fehlgeschlagen, siehe {SERVICE}."));
    }

    let build = windows_build();
    let installed = lines(&dir.join(INSTALLED)).unwrap_or_default();
    let before = installed.first().and_then(|l| value(l, "windows_build"));
    row(
        "Windows-Build",
        format!("{} (bei der Installation: {})", build.as_deref().unwrap_or("unbekannt"), before.unwrap_or("-")),
    );
    if let (Some(b), Some(now)) = (before, build.as_deref()) {
        if b != now {
            warn.push(format!(
                "Windows-Build seit der Installation geändert: {b} -> {now}. Bitte den Taster neu testen, danach \"install\" erneut ausführen."
            ));
        }
    } else if running {
        warn.push("Kein Vergleich des Windows-Builds möglich.".into());
    }

    let set = power_button_setting();
    row("Netzschalter", action_name(set.active()));
    if set.active() != Some(0) {
        warn.push(format!(
            "Der Netzschalter steht auf \"{}\" statt \"Nichts unternehmen\". Nur damit wurde getestet.",
            action_name(set.active())
        ));
    } else if Setting::has_battery() && set.dc != Some(0) {
        warn.push(format!(
            "Im Akkubetrieb steht der Netzschalter auf \"{}\" statt \"Nichts unternehmen\".",
            action_name(set.dc)
        ));
    }
    println!("\n  Protokolle: {}", dir.display());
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
        l.extend(log(&["\"SESSION_ENDED\",\"code\":0,\"error\":\"\"", "\"SESSION_FAILED\",\"error\":\"kaputt\""]));
        let s = summarize(&l);
        assert!(!s.session);
        assert_eq!(s.last_error.as_deref(), Some("kaputt"));
        l.extend(log(&["\"SESSION_REBUILT\""]));
        assert_eq!(summarize(&l), Summary { session: true, ..Summary::default() });
        l.extend(log(&["\"SERVICE_STOPPED\""]));
        assert!(!summarize(&l).session);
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

//! `powerlog list [N]`: all presses, or the last N, as a table. Read-only, no administrator needed.

use std::io::Write;

use crate::service::engine::PRESSES;
use crate::service::journal::{lines, value};
use crate::win::data_dir;

/// One line of events.jsonl as a table row. The time stays as it was logged, including its zone.
fn row(line: &str) -> String {
    let time = value(line, "time").filter(|_| line.ends_with('}'));
    let parts = time.and_then(|t| Some((t.get(..10)?, t.get(11..23)?, t.get(23..)?)));
    match (value(line, "nr"), parts) {
        (Some(nr), Some((date, clock, zone))) => format!("{nr:>6}  {date}  {clock}  {zone}"),
        _ => format!("     ?  incomplete line: {line}"),
    }
}

fn table(presses: &[String], last: Option<usize>) -> String {
    if presses.is_empty() {
        return "No press logged yet.\n".into();
    }
    let from = presses.len() - last.unwrap_or(usize::MAX).min(presses.len());
    let mut out = String::from("   No.  Date        Time          UTC offset\n");
    for l in &presses[from..] {
        out += &row(l);
        out.push('\n');
    }
    out += &match presses.len() {
        n if from > 0 => format!("\n{} of {n} entries\n", n - from),
        1 => "\n1 entry\n".into(),
        n => format!("\n{n} entries\n"),
    };
    out
}

pub fn run(last: Option<usize>) -> i32 {
    let read = data_dir().and_then(|d| {
        let p = d.join(PRESSES);
        lines(&p).map_err(|e| format!("{} is not readable: {e}", p.display()))
    });
    match read {
        Ok(l) => {
            // A closed pipe, e.g. `| Select-Object -First 5`, is not an error.
            let _ = std::io::stdout().write_all(table(&l, last).as_bytes());
            0
        }
        Err(e) => {
            eprintln!("ERROR: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(nr: u32, time: &str) -> String {
        format!("{{\"nr\":{nr},\"time\":\"{time}\",\"event\":\"POWER_BUTTON_PRESSED\"}}")
    }

    #[test]
    fn shows_all_or_the_last_presses() {
        let l = [press(6, "2026-12-25T12:56:42.751+01:00"), press(7, "2026-12-25T12:56:42.945+01:00")];
        let all = table(&l, None);
        assert!(all.contains("     6  2026-12-25  12:56:42.751  +01:00\n     7  2026-12-25  12:56:42.945"));
        assert!(all.ends_with("\n2 entries\n"));
        let one = table(&l, Some(1));
        assert!(!one.contains("42.751") && one.contains("42.945"));
        assert!(one.ends_with("\n1 of 2 entries\n"));
        assert_eq!(table(&l, Some(99)), all);
        assert!(table(&[], None).contains("No press logged"));
    }

    #[test]
    fn torn_line_is_shown_as_such() {
        assert!(row("{\"nr\":3,\"time\":\"2026-").contains("incomplete line"));
    }
}

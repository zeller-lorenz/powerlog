//! One thread receives everything the listeners hear, saves it raw and collects what the
//! evaluation needs.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use crate::analysis::{Source, Tally};
use crate::etw::{Decoder, Field, RawEvent, KERNEL_POWER};
use crate::win::{fmt_time, guid_eq, guid_str, hex, js};
use crate::{hid, syslog};

pub enum Msg {
    Etw(RawEvent),
    Hid { time: i64, device: String, report: Vec<u8>, pressed: Vec<u16> },
    Sys(String),
    /// Progress of the guided test, so the raw file can be read on its own.
    Mark { time: i64, text: String },
}

#[derive(Default)]
pub struct Recording {
    pub tally: Tally,
    pub lines: u64,
    /// Gaps in the record numbers of the "System" log.
    pub sys_missing: u64,
    /// "System" entries that could not be interpreted (they are still in the raw file).
    pub sys_unreadable: u64,
    pub write_error: Option<String>,
}

pub fn json_fields(f: &[Field]) -> String {
    let v: Vec<String> = f.iter().map(|f| format!("{}:{}", js(&f.name), js(&f.value))).collect();
    format!("{{{}}}", v.join(","))
}

pub fn run(rx: Receiver<Msg>, path: &Path) -> Recording {
    let mut rec = Recording::default();
    let mut out = match File::create(path) {
        Ok(f) => Some(BufWriter::with_capacity(1 << 20, f)),
        Err(e) => {
            rec.write_error = Some(e.to_string());
            None
        }
    };
    let mut decoder = Decoder::default();
    let mut last_record: Option<u64> = None;
    let mut synced = Instant::now();
    loop {
        let msg = match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(m) => Some(m),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if let Some(m) = msg {
            let line = handle(m, &mut rec, &mut decoder, &mut last_record);
            rec.lines += 1;
            if let Some(o) = &mut out {
                if let Err(e) = writeln!(o, "{line}") {
                    rec.write_error.get_or_insert(e.to_string());
                }
            }
        }
        // Once a second onto the disk, in case a press powers the PC off after all.
        if synced.elapsed() > Duration::from_secs(1) {
            save(&mut out, &mut rec);
            synced = Instant::now();
        }
    }
    save(&mut out, &mut rec);
    rec
}

fn save(out: &mut Option<BufWriter<File>>, rec: &mut Recording) {
    if let Some(o) = out {
        if let Err(e) = o.flush().and_then(|_| o.get_ref().sync_data()) {
            rec.write_error.get_or_insert(e.to_string());
        }
    }
}

fn handle(m: Msg, rec: &mut Recording, dec: &mut Decoder, last: &mut Option<u64>) -> String {
    match m {
        Msg::Mark { time, text } => {
            format!("{{\"time\":{},\"source\":\"test\",\"text\":{}}}", js(&fmt_time(time)), js(&text))
        }
        Msg::Etw(ev) => {
            let h = &ev.header;
            let d = h.EventDescriptor;
            let ours = guid_eq(&h.ProviderId, &KERNEL_POWER);
            let x = dec_if(ours, dec, &ev);
            if ours {
                let base = format!("ID {} {}", d.Id, x.0);
                rec.tally.add(Source::Etw, base.trim(), &x.1, h.TimeStamp);
            }
            format!(
                "{{\"time\":{},\"filetime\":{},\"source\":\"etw\",\"provider\":\"{}\",\"id\":{},\"version\":{},\"level\":{},\"opcode\":{},\"task\":{},\"task_name\":{},\"keyword\":\"0x{:016X}\",\"pid\":{},\"tid\":{},\"fields\":{},\"decoded\":{},\"data\":\"{}\"}}",
                js(&fmt_time(h.TimeStamp)), h.TimeStamp, guid_str(&h.ProviderId), d.Id, d.Version,
                d.Level, d.Opcode, d.Task, js(&x.0), d.Keyword, h.ProcessId, h.ThreadId,
                json_fields(&x.1), x.2, hex(&ev.data)
            )
        }
        Msg::Hid { time, device, report, pressed } => {
            for u in &pressed {
                let key = format!("{device}: {} (0x{u:02X})", hid::usage_name(*u));
                rec.tally.add(Source::Hid, &key, &[], time);
            }
            format!(
                "{{\"time\":{},\"filetime\":{time},\"source\":\"hid\",\"device\":{},\"pressed\":{pressed:?},\"data\":\"{}\"}}",
                js(&fmt_time(time)), js(&device), hex(&report)
            )
        }
        Msg::Sys(xml) => match syslog::parse(&xml) {
            Some(e) => {
                if let Some(l) = *last {
                    rec.sys_missing += e.record.saturating_sub(l + 1);
                }
                *last = Some(last.unwrap_or(0).max(e.record));
                let base = format!("{} ID {}", e.provider, e.id);
                rec.tally.add(Source::System, &base, &e.fields, e.time);
                format!(
                    "{{\"time\":{},\"filetime\":{},\"source\":\"system\",\"provider\":{},\"id\":{},\"record\":{},\"fields\":{},\"xml\":{}}}",
                    js(&fmt_time(e.time)), e.time, js(&e.provider), e.id, e.record,
                    json_fields(&e.fields), js(&xml)
                )
            }
            None => {
                rec.sys_unreadable += 1;
                format!("{{\"source\":\"system\",\"xml\":{}}}", js(&xml))
            }
        },
    }
}

fn dec_if(ours: bool, dec: &mut Decoder, ev: &RawEvent) -> (String, Vec<Field>, bool) {
    if !ours {
        return (String::new(), Vec::new(), false);
    }
    let d = dec.decode(ev);
    (d.task, d.fields, d.complete)
}

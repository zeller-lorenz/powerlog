//! Subscription to the Windows event log "System".

use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;

use windows_sys::Win32::System::EventLog::*;

use crate::etw::Field;
use crate::diagnose::record::Msg;
use crate::win::{from_wide, last_err, wide};

struct Ctx {
    tx: Sender<Msg>,
    seen: AtomicU64,
    error: AtomicU32,
}

unsafe extern "system" fn on_event(
    action: EVT_SUBSCRIBE_NOTIFY_ACTION,
    ctx: *const c_void,
    ev: EVT_HANDLE,
) -> u32 {
    let ctx = &*(ctx as *const Ctx);
    if action != EvtSubscribeActionDeliver {
        ctx.error.store(ev as u32, Ordering::SeqCst); // the handle carries the error code here
        return 0;
    }
    let (mut need, mut props) = (0u32, 0u32);
    EvtRender(0, ev, EvtRenderEventXml, 0, null_mut(), &mut need, &mut props);
    let mut b = vec![0u16; need as usize / 2 + 1];
    let size = (b.len() * 2) as u32;
    if EvtRender(0, ev, EvtRenderEventXml, size, b.as_mut_ptr() as *mut _, &mut need, &mut props) != 0
    {
        ctx.seen.fetch_add(1, Ordering::Relaxed);
        let _ = ctx.tx.send(Msg::Sys(from_wide(&b)));
    } else {
        ctx.error.store(windows_sys::Win32::Foundation::GetLastError(), Ordering::SeqCst);
    }
    0
}

pub struct Listener {
    sub: EVT_HANDLE,
    ctx: Box<Ctx>,
}

impl Listener {
    pub fn start(tx: Sender<Msg>) -> Result<Self, String> {
        Self::subscribe(tx, EvtSubscribeToFutureEvents)
    }

    fn subscribe(tx: Sender<Msg>, flags: u32) -> Result<Self, String> {
        let ctx = Box::new(Ctx { tx, seen: AtomicU64::new(0), error: AtomicU32::new(0) });
        let (channel, query) = (wide("System"), wide("*"));
        let sub = unsafe {
            EvtSubscribe(
                0,
                null_mut(),
                channel.as_ptr(),
                query.as_ptr(),
                0,
                &*ctx as *const Ctx as *const c_void,
                Some(on_event),
                flags,
            )
        };
        if sub == 0 {
            return Err(format!("EvtSubscribe: {}", last_err()));
        }
        Ok(Self { sub, ctx })
    }

    /// Closes the subscription; returns an error Windows reported meanwhile.
    pub fn stop(self) -> Option<String> {
        unsafe { EvtClose(self.sub) }; // waits for a running callback
        match self.ctx.error.load(Ordering::SeqCst) {
            0 => None,
            e => Some(crate::win::err_text(e)),
        }
    }
}

pub struct SysEvent {
    pub provider: String,
    pub id: u32,
    pub record: u64,
    pub time: i64,
    pub fields: Vec<Field>,
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> Option<&'a str> {
    let i = s.find(a)? + a.len();
    let j = s[i..].find(b)? + i;
    Some(&s[i..j])
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    between(tag, &format!("{name}='"), "'").or_else(|| between(tag, &format!("{name}=\""), "\""))
}

pub fn parse(xml: &str) -> Option<SysEvent> {
    let provider = attr(between(xml, "<Provider ", ">")?, "Name")?.to_string();
    let id = between(xml, "<EventID", "</EventID>")?.split_once('>')?.1.parse().ok()?;
    let record = between(xml, "<EventRecordID>", "</EventRecordID>")?.parse().ok()?;
    let time = crate::win::parse_utc(attr(between(xml, "<TimeCreated ", ">")?, "SystemTime")?)?;
    let mut fields = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Data Name=") {
        rest = &rest[i..];
        let Some((tag, tail)) = rest.split_once('>') else { break };
        if !tag.ends_with('/') {
            let value = tail.split('<').next().unwrap_or("").to_string();
            let number = matches!(value.as_str(), "true" | "false")
                || value.parse::<u32>().is_ok()
                || value.strip_prefix("0x").is_some_and(|h| u32::from_str_radix(h, 16).is_ok());
            fields.push(Field { name: attr(tag, "Name").unwrap_or("").to_string(), value, number });
        }
        rest = tail;
    }
    Some(SysEvent { provider, id, record, time, fields })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads existing entries of the real log to check delivery and parsing.
    #[test]
    fn existing_system_entries_are_delivered_and_parsed() {
        let (tx, rx) = std::sync::mpsc::channel();
        let l = Listener::subscribe(tx, EvtSubscribeStartAtOldestRecord).unwrap();
        let mut n = 0;
        while n < 500 {
            match rx.recv_timeout(std::time::Duration::from_secs(10)) {
                Ok(Msg::Sys(x)) => {
                    let e = parse(&x).unwrap_or_else(|| panic!("not readable: {x}"));
                    assert!(!e.provider.is_empty() && e.record > 0);
                    n += 1;
                }
                _ => break,
            }
        }
        println!("{n} entries read");
        assert!(n > 0);
        assert_eq!(l.stop(), None);
    }
}

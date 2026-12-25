//! Real-time ETW session on Microsoft-Windows-Kernel-Power, plus decoding with this PC's manifest.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER,
    ERROR_WMI_INSTANCE_NOT_FOUND,
};
use windows_sys::Win32::System::Diagnostics::Etw::*;

use crate::win::{err_text, from_pwstr, guid_eq, js, wide};

pub const KERNEL_POWER: GUID = GUID::from_u128(0x331c3b3a_2005_44c2_ac5e_77220c37d6b4);
/// Windows inserts events of this provider into a real-time stream when it had to drop some.
const LOST_EVENT: GUID = GUID::from_u128(0x6a399ae0_4bc6_4de9_870b_3657f8947e7e);

/// How a session is set up. The two uses differ: the test records everything, the service one ID.
pub struct Options {
    pub name: &'static str,
    /// Only these event IDs; empty means all.
    pub ids: &'static [u16],
    pub buffer_kb: u32,
    /// 1 = QPC, 2 = system time. QPC ignores clock corrections, so in a session that runs for
    /// weeks its times would drift away from the wall clock.
    pub clock: u32,
}

pub const DIAGNOSE: Options =
    Options { name: "PowerLogDiagnose", ids: &[], buffer_kb: 256, clock: 1 };
pub const SERVICE: Options =
    Options { name: "PowerLogService", ids: &[555], buffer_kb: 64, clock: 2 };
/// Name of the service session before version 0.6.0; only used to clean it up when updating.
pub const SERVICE_BEFORE_0_6: Options = Options { name: "PowerLogDienst", ..SERVICE };

pub enum Signal {
    Event(RawEvent),
    /// Windows delivers nothing more; carries the result of ProcessTrace.
    Ended(u32),
}

pub type Sink = Box<dyn Fn(Signal) + Send + Sync>;

#[repr(C)]
struct Props {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 128],
}

fn props(o: &Options) -> Box<Props> {
    let mut b: Box<Props> = Box::new(unsafe { std::mem::zeroed() });
    b.p.Wnode.BufferSize = std::mem::size_of::<Props>() as u32;
    b.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    b.p.Wnode.ClientContext = o.clock;
    b.p.BufferSize = o.buffer_kb;
    b.p.MinimumBuffers = 64;
    b.p.MaximumBuffers = 256;
    b.p.FlushTimer = 1;
    b.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    b.p.LoggerNameOffset = std::mem::offset_of!(Props, name) as u32;
    b
}

/// An event exactly as Windows delivered it.
pub struct RawEvent {
    pub header: EVENT_HEADER,
    pub data: Vec<u8>,
}

struct Ctx {
    sink: Sink,
    ids: &'static [u16],
    /// Events that the ID filter should have kept out.
    foreign: AtomicU64,
    seen: AtomicU64,
    lost_notes: AtomicU64,
}

impl Ctx {
    fn new(sink: Sink, ids: &'static [u16]) -> Self {
        let zero = || AtomicU64::new(0);
        Ctx { sink, ids, foreign: zero(), seen: zero(), lost_notes: zero() }
    }
}

unsafe extern "system" fn on_event(r: *mut EVENT_RECORD) {
    let r = &*r;
    let ctx = &*(r.UserContext as *const Ctx);
    if !ctx.ids.is_empty()
        && guid_eq(&r.EventHeader.ProviderId, &KERNEL_POWER)
        && !ctx.ids.contains(&r.EventHeader.EventDescriptor.Id)
    {
        ctx.foreign.fetch_add(1, Ordering::Relaxed);
        return;
    }
    let data = if r.UserData.is_null() || r.UserDataLength == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(r.UserData as *const u8, r.UserDataLength as usize).to_vec()
    };
    if guid_eq(&r.EventHeader.ProviderId, &KERNEL_POWER) {
        ctx.seen.fetch_add(1, Ordering::Relaxed);
    } else if guid_eq(&r.EventHeader.ProviderId, &LOST_EVENT) {
        ctx.lost_notes.fetch_add(1, Ordering::Relaxed);
    }
    (ctx.sink)(Signal::Event(RawEvent { header: r.EventHeader, data }));
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lost {
    pub events: u32,
    pub buffers: u32,
    pub notes: u64,
}

impl Lost {
    pub fn any(&self) -> bool {
        self.events > 0 || self.buffers > 0 || self.notes > 0
    }
}

fn lost_from(p: &Props, notes: u64) -> Lost {
    Lost {
        events: p.p.EventsLost,
        buffers: p.p.RealTimeBuffersLost.saturating_add(p.p.LogBuffersLost),
        notes,
    }
}

/// Whether a session with this name exists. Works without administrator rights: Windows then
/// answers "access denied" for an existing session and "not found" otherwise.
pub fn exists(o: &Options) -> Result<bool, u32> {
    let name = wide(o.name);
    let none = CONTROLTRACE_HANDLE { Value: 0 };
    match unsafe {
        ControlTraceW(none, name.as_ptr(), &mut props(o).p, EVENT_TRACE_CONTROL_QUERY)
    } {
        0 | ERROR_ACCESS_DENIED => Ok(true),
        ERROR_WMI_INSTANCE_NOT_FOUND => Ok(false),
        e => Err(e),
    }
}

/// Ends a session that an earlier process left behind.
pub fn stop_by_name(o: &Options) -> u32 {
    let name = wide(o.name);
    let none = CONTROLTRACE_HANDLE { Value: 0 };
    unsafe { ControlTraceW(none, name.as_ptr(), &mut props(o).p, EVENT_TRACE_CONTROL_STOP) }
}

/// EVENT_FILTER_EVENT_ID as 16-bit words: FilterIn=TRUE + Reserved=0, Count, the IDs.
fn id_filter(ids: &[u16]) -> Vec<u16> {
    let mut v = vec![1, ids.len() as u16];
    v.extend_from_slice(ids);
    v
}

pub struct Session {
    options: &'static Options,
    /// A session of the same name was left over and has been ended.
    pub replaced_orphan: bool,
    handle: CONTROLTRACE_HANDLE,
    consumer: PROCESSTRACE_HANDLE,
    thread: Option<JoinHandle<u32>>,
    ctx: Arc<Ctx>,
    stopped: bool,
}

fn consume(
    source: &str,
    realtime: bool,
    ctx: &Arc<Ctx>,
) -> Result<(PROCESSTRACE_HANDLE, JoinHandle<u32>), String> {
    unsafe {
        let mut name = wide(source);
        let mut log: EVENT_TRACE_LOGFILEW = std::mem::zeroed();
        let mut mode = PROCESS_TRACE_MODE_EVENT_RECORD;
        if realtime {
            log.LoggerName = name.as_mut_ptr();
            mode |= PROCESS_TRACE_MODE_REAL_TIME;
        } else {
            log.LogFileName = name.as_mut_ptr();
        }
        log.Anonymous1.ProcessTraceMode = mode;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        log.Context = Arc::as_ptr(ctx) as *mut c_void;
        let h = OpenTraceW(&mut log);
        if h.Value == u64::MAX {
            return Err(format!("OpenTrace: {}", crate::win::last_err()));
        }
        // The thread keeps the context alive for as long as callbacks can arrive.
        let (keep, value) = (ctx.clone(), h.Value);
        let t = std::thread::spawn(move || {
            let h = PROCESSTRACE_HANDLE { Value: value };
            let r = ProcessTrace(&h, 1, std::ptr::null(), std::ptr::null());
            (keep.sink)(Signal::Ended(r));
            r
        });
        Ok((h, t))
    }
}

impl Session {
    pub fn start(options: &'static Options, sink: Sink) -> Result<Self, String> {
        let name = wide(options.name);
        let mut replaced_orphan = false;
        let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
        unsafe {
            let mut r = StartTraceW(&mut handle, name.as_ptr(), &mut props(options).p);
            if r == ERROR_ALREADY_EXISTS {
                // Left over from an earlier run that was killed.
                replaced_orphan = stop_by_name(options) == 0;
                r = StartTraceW(&mut handle, name.as_ptr(), &mut props(options).p);
            }
            if r != 0 {
                return Err(format!("StartTrace: {} (error {r})", err_text(r)));
            }
        }
        let ctx = Arc::new(Ctx::new(sink, options.ids));
        let mut s = Session {
            options,
            replaced_orphan,
            handle,
            consumer: PROCESSTRACE_HANDLE { Value: u64::MAX },
            thread: None,
            ctx,
            stopped: false,
        };
        let (h, t) = consume(options.name, true, &s.ctx)?; // on error, Drop stops the session
        s.consumer = h;
        s.thread = Some(t);
        let mut ids = id_filter(options.ids);
        let mut desc = EVENT_FILTER_DESCRIPTOR {
            Ptr: ids.as_mut_ptr() as u64,
            Size: (ids.len() * 2) as u32,
            Type: EVENT_FILTER_TYPE_EVENT_ID,
        };
        let mut params: ENABLE_TRACE_PARAMETERS = unsafe { std::mem::zeroed() };
        params.Version = ENABLE_TRACE_PARAMETERS_VERSION_2;
        params.EnableFilterDesc = &mut desc;
        params.FilterDescCount = 1;
        // Level 0xFF and every keyword bit: only the ID filter, if any, holds events back.
        let r = unsafe {
            EnableTraceEx2(
                handle,
                &KERNEL_POWER,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER,
                0xFF,
                u64::MAX,
                0,
                0,
                if options.ids.is_empty() { std::ptr::null() } else { &params },
            )
        };
        if r != 0 {
            return Err(format!("EnableTraceEx2: {} (error {r})", err_text(r)));
        }
        Ok(s)
    }

    pub fn seen(&self) -> u64 {
        self.ctx.seen.load(Ordering::Relaxed)
    }

    pub fn foreign(&self) -> u64 {
        self.ctx.foreign.load(Ordering::Relaxed)
    }

    /// Windows' loss counters while the session is running; fails once the session is gone.
    pub fn lost(&self) -> Result<Lost, u32> {
        let mut p = props(self.options);
        let r = unsafe {
            ControlTraceW(self.handle, std::ptr::null(), &mut p.p, EVENT_TRACE_CONTROL_QUERY)
        };
        if r != 0 {
            return Err(r);
        }
        Ok(lost_from(&p, self.ctx.lost_notes.load(Ordering::Relaxed)))
    }

    /// Stops the session, waits until every buffered event is delivered, returns Windows' loss counters.
    pub fn stop(mut self) -> Result<Lost, String> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<Lost, String> {
        self.stopped = true;
        let mut p = props(self.options);
        let r = unsafe {
            ControlTraceW(self.handle, std::ptr::null(), &mut p.p, EVENT_TRACE_CONTROL_STOP)
        };
        if r != 0 && self.consumer.Value != u64::MAX {
            // Without a stopped session only this makes ProcessTrace return.
            unsafe { CloseTrace(self.consumer) };
            self.consumer.Value = u64::MAX;
        }
        let trace = self.thread.take().map(|t| t.join().unwrap_or(u32::MAX)).unwrap_or(0);
        if self.consumer.Value != u64::MAX {
            unsafe { CloseTrace(self.consumer) };
        }
        if r != 0 {
            return Err(format!("ControlTrace: {} (error {r})", err_text(r)));
        }
        if trace != 0 {
            return Err(format!("ProcessTrace: {} (error {trace})", err_text(trace)));
        }
        Ok(lost_from(&p, self.ctx.lost_notes.load(Ordering::Relaxed)))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.stopped {
            let _ = self.shutdown();
        }
    }
}

// ---------------------------------------------------------------- manifest

pub struct Field {
    pub name: String,
    pub value: String,
    pub number: bool,
}

pub fn json_fields(f: &[Field]) -> String {
    let v: Vec<String> = f.iter().map(|f| format!("{}:{}", js(&f.name), js(&f.value))).collect();
    format!("{{{}}}", v.join(","))
}

/// TRACE_EVENT_INFO in an 8-byte aligned buffer.
struct Info(Vec<u64>);

impl Info {
    fn get(&self) -> &TRACE_EVENT_INFO {
        unsafe { &*(self.0.as_ptr() as *const TRACE_EVENT_INFO) }
    }
    fn text(&self, off: u32) -> String {
        if off == 0 {
            return String::new();
        }
        unsafe { from_pwstr((self.0.as_ptr() as *const u8).add(off as usize) as *const u16) }
            .trim()
            .to_string()
    }
    fn prop(&self, i: usize) -> &EVENT_PROPERTY_INFO {
        unsafe { &*self.get().EventPropertyInfoArray.as_ptr().add(i) }
    }
    fn top(&self) -> usize {
        self.get().TopLevelPropertyCount as usize
    }
    fn task(&self) -> String {
        self.text(self.get().TaskNameOffset)
    }
}

/// Asks for the size, then for the data, in an 8-byte aligned buffer. The size can be outdated by
/// the second call (seen when two threads read the manifest at once), so it is asked for again.
fn read_sized<T>(call: impl Fn(*mut T, *mut u32) -> u32) -> Result<Vec<u64>, u32> {
    let mut b: Vec<u64> = Vec::new();
    let mut r = ERROR_INSUFFICIENT_BUFFER;
    for _ in 0..20 {
        let mut n = (b.len() * 8) as u32;
        let p = if b.is_empty() { null_mut() } else { b.as_mut_ptr() as *mut T };
        r = call(p, &mut n);
        match r {
            0 if !b.is_empty() => return Ok(b),
            ERROR_INSUFFICIENT_BUFFER => b = vec![0u64; (n as usize).div_ceil(8) + 1],
            _ => break,
        }
    }
    Err(r)
}

fn load_info(call: impl Fn(*mut TRACE_EVENT_INFO, *mut u32) -> u32) -> Option<Info> {
    read_sized(call).ok().map(Info)
}

pub struct EventDef {
    pub id: u16,
    pub version: u8,
    pub level: u8,
    pub keyword: u64,
    pub task: String,
    pub channel: String,
    pub message: String,
    pub fields: Vec<String>,
}

/// Every event definition of the provider in the manifest installed on this PC.
pub fn manifest() -> Result<Vec<EventDef>, String> {
    unsafe {
        let b = read_sized(|p, n| TdhEnumerateManifestProviderEvents(&KERNEL_POWER, p, n))
            .map_err(|r| format!("{} (error {r})", err_text(r)))?;
        let p = b.as_ptr() as *const PROVIDER_EVENT_INFO;
        let first = std::ptr::addr_of!((*p).EventDescriptorsArray) as *const EVENT_DESCRIPTOR;
        let mut out = Vec::new();
        for i in 0..(*p).NumberOfEvents as usize {
            let d = std::ptr::read(first.add(i));
            let info =
                load_info(|b, n| TdhGetManifestEventInformation(&KERNEL_POWER, &d, b, n));
            let mut e = EventDef {
                id: d.Id,
                version: d.Version,
                level: d.Level,
                keyword: d.Keyword,
                task: String::new(),
                channel: String::new(),
                message: String::new(),
                fields: Vec::new(),
            };
            if let Some(info) = info {
                e.task = info.task();
                e.channel = info.text(info.get().ChannelNameOffset);
                e.message = info.text(info.get().EventMessageOffset);
                e.fields = (0..info.top()).map(|k| info.text(info.prop(k).NameOffset)).collect();
            }
            out.push(e);
        }
        out.sort_by_key(|e| (e.id, e.version));
        Ok(out)
    }
}

#[derive(Default)]
pub struct Decoder {
    cache: HashMap<(u16, u8), Info>,
}

pub struct Decoded {
    pub task: String,
    pub fields: Vec<Field>,
    /// False when the payload could not be read completely; the raw bytes are saved either way.
    pub complete: bool,
}

impl Decoder {
    pub fn decode(&mut self, ev: &RawEvent) -> Decoded {
        let d = ev.header.EventDescriptor;
        let mut rec: EVENT_RECORD = unsafe { std::mem::zeroed() };
        rec.EventHeader = ev.header;
        rec.UserData = ev.data.as_ptr() as *mut c_void;
        rec.UserDataLength = ev.data.len() as u16;
        let key = (d.Id, d.Version);
        // A failure is not remembered: early at boot the manifest may not be readable yet.
        if !self.cache.contains_key(&key) {
            let i = load_info(|b, n| unsafe {
                TdhGetEventInformation(&rec, 0, std::ptr::null(), b, n)
            });
            if let Some(i) = i {
                self.cache.insert(key, i);
            }
        }
        match self.cache.get(&key) {
            None => Decoded { task: String::new(), fields: Vec::new(), complete: false },
            Some(i) => {
                let (fields, complete) = read_fields(i, ev);
                Decoded { task: i.task(), fields, complete }
            }
        }
    }
}

fn read_fields(info: &Info, ev: &RawEvent) -> (Vec<Field>, bool) {
    let ptr_size = if ev.header.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER as u16 != 0 { 4 } else { 8 };
    let mut rest: &[u8] = &ev.data;
    let mut out = Vec::new();
    let mut ints: Vec<u16> = Vec::new(); // values that later fields use as length or count
    for i in 0..info.top() {
        let p = info.prop(i);
        let name = info.text(p.NameOffset);
        if p.Flags & PropertyStruct != 0 {
            return (out, false);
        }
        let ty = unsafe { p.Anonymous1.nonStructType };
        let param = |idx: u16| ints.get(idx as usize).copied().unwrap_or(0);
        let count = unsafe {
            if p.Flags & PropertyParamCount != 0 {
                param(p.Anonymous2.countPropertyIndex)
            } else {
                p.Anonymous2.count
            }
        };
        let by_param = p.Flags & PropertyParamLength != 0;
        let length = unsafe {
            if by_param { param(p.Anonymous3.lengthPropertyIndex) } else { p.Anonymous3.length }
        };
        let mut texts = Vec::new();
        let mut int = 0u16;
        for _ in 0..count {
            if by_param && length == 0 {
                texts.push(String::new());
                continue;
            }
            let mut buf = vec![0u16; 1024];
            let (mut used, mut r);
            loop {
                let mut n = (buf.len() * 2) as u32;
                used = 0u16;
                r = unsafe {
                    TdhFormatProperty(
                        info.get(),
                        std::ptr::null(),
                        ptr_size,
                        ty.InType,
                        ty.OutType,
                        length,
                        rest.len() as u16,
                        rest.as_ptr(),
                        &mut n,
                        buf.as_mut_ptr(),
                        &mut used,
                    )
                };
                if r == ERROR_INSUFFICIENT_BUFFER && (n as usize) > buf.len() * 2 {
                    buf.resize(n as usize / 2 + 1, 0);
                    continue;
                }
                break;
            }
            if r != 0 || used as usize > rest.len() {
                return (out, false);
            }
            int = match used {
                1 => rest[0] as u16,
                2.. => u16::from_le_bytes([rest[0], rest[1]]),
                _ => 0,
            };
            rest = &rest[used as usize..];
            texts.push(crate::win::from_wide(&buf));
        }
        ints.push(int);
        // Pointers, 64-bit counters and text vary too much to identify a kind of event.
        let number = count == 1
            && matches!(
                ty.InType as i32,
                TDH_INTYPE_INT8
                    | TDH_INTYPE_UINT8
                    | TDH_INTYPE_INT16
                    | TDH_INTYPE_UINT16
                    | TDH_INTYPE_INT32
                    | TDH_INTYPE_UINT32
                    | TDH_INTYPE_HEXINT32
                    | TDH_INTYPE_BOOLEAN
            );
        out.push(Field { name, value: texts.join(","), number });
    }
    (out, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_of_this_pc_is_readable() {
        let m = manifest().unwrap();
        assert!(m.len() > 100);
        let e = m.iter().find(|e| e.id == 528).expect("528 is in this PC's manifest");
        assert_eq!(e.fields, ["Event", "Intent"]);
    }

    /// Decodes a payload laid out like the manifest says. The bytes are arbitrary numbers
    /// for the field reader, not a claim about what a button press looks like.
    #[test]
    fn decoder_reads_fields_by_manifest() {
        let def = manifest().unwrap();
        let e = def.iter().find(|e| e.id == 528).unwrap();
        let mut h: EVENT_HEADER = unsafe { std::mem::zeroed() };
        h.ProviderId = KERNEL_POWER;
        h.Flags = EVENT_HEADER_FLAG_64_BIT_HEADER as u16;
        h.EventDescriptor.Id = e.id;
        h.EventDescriptor.Version = e.version;
        h.EventDescriptor.Level = e.level;
        h.EventDescriptor.Keyword = e.keyword;
        let data = [7u32, 9].iter().flat_map(|v| v.to_le_bytes()).collect();
        let d = Decoder::default().decode(&RawEvent { header: h, data });
        assert!(d.complete);
        let got: Vec<_> = d.fields.iter().map(|f| (f.name.as_str(), f.value.as_str())).collect();
        assert_eq!(got, [("Event", "7"), ("Intent", "9")]);
    }

    /// Without administrator rights the session must fail with a clear message, not hang.
    #[test]
    fn session_without_admin_reports_access_denied() {
        if crate::win::is_elevated() {
            return;
        }
        // Its own name: the installed service may be running and using the real one.
        const TEST: Options = Options { name: "PowerLogTest", ..SERVICE };
        let e = Session::start(&TEST, Box::new(|_| {})).err().expect("needs administrator");
        assert!(e.contains("error 5"), "{e}");
    }

    /// Runs the receiving code on a trace file recorded by Windows (POWERLOG_TEST_ETL=path).
    #[test]
    fn receives_events_from_a_trace_file() {
        let Ok(path) = std::env::var("POWERLOG_TEST_ETL") else {
            println!("POWERLOG_TEST_ETL not set, skipped");
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let ctx = Arc::new(Ctx::new(Box::new(move |s| drop(tx.send(s))), &[]));
        let (h, t) = consume(&path, false, &ctx).unwrap();
        assert_eq!(t.join().unwrap(), 0);
        unsafe { CloseTrace(h) };
        let mut dec = Decoder::default();
        let (mut all, mut ours, mut complete, mut first) = (0, 0, 0, None);
        for m in rx.try_iter() {
            let Signal::Event(e) = m else { continue };
            all += 1;
            first.get_or_insert(e.header.TimeStamp);
            if guid_eq(&e.header.ProviderId, &KERNEL_POWER) {
                ours += 1;
                complete += dec.decode(&e).complete as u32;
            }
        }
        println!("{all} events, {ours} from Kernel-Power, {complete} of them fully decoded, starting {}",
            crate::win::fmt_time(first.unwrap_or(0)));
        assert!(all > 0);
    }

    #[test]
    fn outdated_size_is_asked_for_again() {
        let sizes = std::cell::RefCell::new(vec![16u32, 64, 64]);
        let b = read_sized(|p: *mut u8, n| unsafe {
            let need = sizes.borrow_mut().remove(0);
            if p.is_null() || *n < need {
                *n = need;
                return ERROR_INSUFFICIENT_BUFFER;
            }
            0
        });
        assert!(b.unwrap().len() * 8 >= 64);
        assert_eq!(read_sized(|_: *mut u8, _| 5), Err(5));
    }

    #[test]
    fn id_filter_has_the_documented_layout() {
        let v = id_filter(&[555]);
        let f = unsafe { &*(v.as_ptr() as *const EVENT_FILTER_EVENT_ID) };
        assert!(f.FilterIn);
        assert_eq!((f.Reserved, f.Count, f.Events[0]), (0, 1, 555));
        assert_eq!(v.len() * 2, std::mem::size_of::<EVENT_FILTER_EVENT_ID>());
    }

    #[test]
    fn missing_session_is_reported_as_missing() {
        const NONE: Options = Options { name: "PowerLogDoesNotExist", ids: &[], buffer_kb: 64, clock: 2 };
        assert_eq!(exists(&NONE), Ok(false));
    }
}

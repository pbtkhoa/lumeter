use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

type CfRef = *const c_void;

const RUSAGE_INFO_V4: i32 = 4;
const UTF8: u32 = 0x0800_0100;
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;
const LEFT_MOUSE_DOWN: u32 = 1;
const LEFT_MOUSE_UP: u32 = 2;
const HID_EVENT_TAP: u32 = 0;
const MOST_NODES: usize = 4000;
const DEEPEST: usize = 24;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub origin: Point,
    pub size: Size,
}

impl Rect {
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.origin.x
            && point.x < self.origin.x + self.size.width
            && point.y >= self.origin.y
            && point.y < self.origin.y + self.size.height
    }

    #[must_use]
    pub fn max_x(&self) -> f64 {
        self.origin.x + self.size.width
    }

    #[must_use]
    pub fn center(&self) -> Point {
        Point {
            x: self.origin.x + self.size.width / 2.0,
            y: self.origin.y + self.size.height / 2.0,
        }
    }
}

#[repr(C)]
struct Timebase {
    numer: u32,
    denom: u32,
}

#[repr(C, align(8))]
struct RusageBuffer([u8; 512]);

#[link(name = "proc")]
unsafe extern "C" {
    fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u8) -> i32;
    fn proc_listchildpids(ppid: i32, buffer: *mut c_void, size: i32) -> i32;
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut Timebase) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithBytes(
        alloc: CfRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> CfRef;
    fn CFStringGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFGetTypeID(value: CfRef) -> usize;
    fn CFStringGetLength(value: CfRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(value: CfRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFArrayGetCount(array: CfRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
    fn CFRetain(value: CfRef) -> CfRef;
    fn CFRelease(value: CfRef);
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> CfRef;
    fn AXUIElementCreateSystemWide() -> CfRef;
    fn AXUIElementCopyAttributeValue(element: CfRef, attribute: CfRef, value: *mut CfRef) -> i32;
    fn AXUIElementPerformAction(element: CfRef, action: CfRef) -> i32;
    fn AXUIElementCopyElementAtPosition(app: CfRef, x: f32, y: f32, element: *mut CfRef) -> i32;
    fn AXUIElementGetPid(element: CfRef, pid: *mut i32) -> i32;
    fn AXUIElementSetMessagingTimeout(element: CfRef, seconds: f32) -> i32;
    fn AXValueGetValue(value: CfRef, kind: u32, out: *mut c_void) -> u8;
    fn CGEventCreate(source: CfRef) -> CfRef;
    fn CGEventGetLocation(event: CfRef) -> Point;
    fn CGEventCreateMouseEvent(source: CfRef, kind: u32, point: Point, button: u32) -> CfRef;
    fn CGEventPost(tap: u32, event: CfRef);
    fn CGWarpMouseCursorPosition(point: Point) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGGetActiveDisplayList(most: u32, displays: *mut u32, count: *mut u32) -> i32;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Usage {
    pub cpu_ns: u64,
    pub interrupt_wakeups: u64,
    pub idle_wakeups: u64,
    pub footprint: u64,
    pub lifetime_peak: u64,
}

fn field(buffer: &[u8], offset: usize) -> u64 {
    buffer
        .get(offset..offset + 8)
        .and_then(|bytes| bytes.try_into().ok())
        .map_or(0, u64::from_ne_bytes)
}

fn ticks_to_ns(ticks: u64) -> u64 {
    static TIMEBASE: OnceLock<(u64, u64)> = OnceLock::new();
    let (numer, denom) = *TIMEBASE.get_or_init(|| {
        let mut info = Timebase { numer: 0, denom: 0 };
        let status = unsafe { mach_timebase_info(&raw mut info) };
        if status == 0 && info.denom != 0 {
            (u64::from(info.numer), u64::from(info.denom))
        } else {
            (1, 1)
        }
    });
    u64::try_from(u128::from(ticks) * u128::from(numer) / u128::from(denom)).unwrap_or(u64::MAX)
}

#[must_use]
pub fn usage(pid: i32) -> Option<Usage> {
    let mut buffer = RusageBuffer([0; 512]);
    let status = unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V4, buffer.0.as_mut_ptr()) };
    if status != 0 {
        return None;
    }
    let bytes = &buffer.0;
    Some(Usage {
        cpu_ns: ticks_to_ns(field(bytes, 16)) + ticks_to_ns(field(bytes, 24)),
        idle_wakeups: field(bytes, 32),
        interrupt_wakeups: field(bytes, 40),
        footprint: field(bytes, 72),
        lifetime_peak: field(bytes, 240),
    })
}

#[must_use]
pub fn children(pid: i32) -> Vec<i32> {
    let mut pids = [0i32; 64];
    let size = i32::try_from(std::mem::size_of_val(&pids)).unwrap_or(0);
    let count = unsafe { proc_listchildpids(pid, pids.as_mut_ptr().cast(), size) };
    let count = usize::try_from(count).unwrap_or(0).min(pids.len());
    pids[..count]
        .iter()
        .copied()
        .filter(|&child| child > 0)
        .collect()
}

struct Owned(CfRef);

impl Owned {
    fn new(value: CfRef) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }

    fn retained(value: CfRef) -> Option<Self> {
        if value.is_null() {
            return None;
        }
        Some(Self(unsafe { CFRetain(value) }))
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) };
    }
}

fn cf_string(text: &str) -> Owned {
    let length = isize::try_from(text.len()).unwrap_or(0);
    let value =
        unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), length, UTF8, 0) };
    Owned::new(value).expect("create CFString")
}

fn rust_string(value: CfRef) -> Option<String> {
    if unsafe { CFGetTypeID(value) != CFStringGetTypeID() } {
        return None;
    }
    let length = unsafe { CFStringGetLength(value) };
    let size = unsafe { CFStringGetMaximumSizeForEncoding(length, UTF8) } + 1;
    let mut buffer = vec![0 as c_char; usize::try_from(size).ok()?];
    let copied = unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), size, UTF8) };
    if copied == 0 {
        return None;
    }
    let text = unsafe { CStr::from_ptr(buffer.as_ptr()) };
    Some(text.to_string_lossy().into_owned())
}

fn attribute(element: CfRef, name: &str) -> Option<Owned> {
    let name = cf_string(name);
    let mut value: CfRef = std::ptr::null();
    let status = unsafe { AXUIElementCopyAttributeValue(element, name.0, &raw mut value) };
    if status != 0 {
        return None;
    }
    Owned::new(value)
}

fn string_attribute(element: CfRef, name: &str) -> Option<String> {
    attribute(element, name).and_then(|value| rust_string(value.0))
}

fn array_items(array: &Owned) -> Vec<Owned> {
    if unsafe { CFGetTypeID(array.0) != CFArrayGetTypeID() } {
        return Vec::new();
    }
    let count = unsafe { CFArrayGetCount(array.0) };
    (0..count)
        .filter_map(|index| Owned::retained(unsafe { CFArrayGetValueAtIndex(array.0, index) }))
        .collect()
}

fn frame(element: CfRef) -> Option<Rect> {
    let position = attribute(element, "AXPosition")?;
    let size = attribute(element, "AXSize")?;
    let mut rect = Rect::default();
    let has_point = unsafe { AXValueGetValue(position.0, AX_POINT, (&raw mut rect.origin).cast()) };
    let has_size = unsafe { AXValueGetValue(size.0, AX_SIZE, (&raw mut rect.size).cast()) };
    (has_point != 0 && has_size != 0).then_some(rect)
}

fn application(pid: i32) -> Owned {
    let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) }).expect("AX application");
    unsafe { AXUIElementSetMessagingTimeout(app.0, 0.5) };
    app
}

fn tray_item(pid: i32) -> Option<Owned> {
    let app = application(pid);
    let bar = attribute(app.0, "AXExtrasMenuBar")?;
    let children = attribute(bar.0, "AXChildren")?;
    array_items(&children).into_iter().next()
}

#[must_use]
pub fn tray_title(pid: i32) -> Option<String> {
    tray_item(pid).and_then(|item| string_attribute(item.0, "AXTitle"))
}

#[must_use]
pub fn tray_frame(pid: i32) -> Option<Rect> {
    tray_item(pid).and_then(|item| frame(item.0))
}

#[must_use]
pub fn shows_money(text: &str) -> bool {
    text.char_indices().any(|(index, ch)| {
        ch == '$'
            && text[index + 1..]
                .chars()
                .next()
                .is_some_and(|next| next.is_ascii_digit())
    })
}

fn window(pid: i32, title: &str) -> Option<Owned> {
    let app = application(pid);
    let windows = attribute(app.0, "AXWindows")?;
    array_items(&windows)
        .into_iter()
        .find(|window| string_attribute(window.0, "AXTitle").as_deref() == Some(title))
}

#[must_use]
pub fn has_window(pid: i32, title: &str) -> bool {
    window(pid, title).is_some()
}

#[must_use]
pub fn window_frame(pid: i32, title: &str) -> Option<Rect> {
    window(pid, title).and_then(|window| frame(window.0))
}

#[must_use]
pub fn window_shows_money(pid: i32, title: &str) -> bool {
    let Some(root) = window(pid, title) else {
        return false;
    };
    let mut stack = vec![(root, 0usize)];
    let mut visited = 0;
    while let Some((element, depth)) = stack.pop() {
        visited += 1;
        if visited > MOST_NODES {
            return false;
        }
        let shows = ["AXValue", "AXTitle", "AXDescription"]
            .iter()
            .filter_map(|name| string_attribute(element.0, name))
            .any(|text| shows_money(&text));
        if shows {
            return true;
        }
        if depth < DEEPEST
            && let Some(children) = attribute(element.0, "AXChildren")
        {
            stack.extend(
                array_items(&children)
                    .into_iter()
                    .map(|child| (child, depth + 1)),
            );
        }
    }
    false
}

#[must_use]
pub fn close_window(pid: i32, title: &str) -> bool {
    let Some(window) = window(pid, title) else {
        return false;
    };
    let Some(button) = attribute(window.0, "AXCloseButton") else {
        return false;
    };
    let press = cf_string("AXPress");
    unsafe { AXUIElementPerformAction(button.0, press.0) == 0 }
}

#[must_use]
pub fn owner_at(point: Point) -> Option<i32> {
    let system = Owned::new(unsafe { AXUIElementCreateSystemWide() })?;
    let mut element: CfRef = std::ptr::null();
    #[expect(
        clippy::cast_possible_truncation,
        reason = "AX hit testing takes f32 screen points"
    )]
    let status = unsafe {
        AXUIElementCopyElementAtPosition(system.0, point.x as f32, point.y as f32, &raw mut element)
    };
    if status != 0 {
        return None;
    }
    let element = Owned::new(element)?;
    let mut pid = 0;
    let status = unsafe { AXUIElementGetPid(element.0, &raw mut pid) };
    (status == 0).then_some(pid)
}

#[must_use]
pub fn displays() -> Vec<Rect> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    let status = unsafe { CGGetActiveDisplayList(16, ids.as_mut_ptr(), &raw mut count) };
    if status != 0 {
        return Vec::new();
    }
    let count = usize::try_from(count).unwrap_or(0).min(ids.len());
    ids[..count]
        .iter()
        .map(|&id| unsafe { CGDisplayBounds(id) })
        .collect()
}

#[must_use]
pub fn main_display() -> Rect {
    unsafe { CGDisplayBounds(CGMainDisplayID()) }
}

#[must_use]
pub fn pointer() -> Point {
    let Some(event) = Owned::new(unsafe { CGEventCreate(std::ptr::null()) }) else {
        return Point::default();
    };
    unsafe { CGEventGetLocation(event.0) }
}

pub fn park_pointer(point: Point) {
    unsafe { CGWarpMouseCursorPosition(point) };
}

pub fn click(point: Point) {
    for kind in [LEFT_MOUSE_DOWN, LEFT_MOUSE_UP] {
        if let Some(event) =
            Owned::new(unsafe { CGEventCreateMouseEvent(std::ptr::null(), kind, point, 0) })
        {
            unsafe { CGEventPost(HID_EVENT_TAP, event.0) };
        }
    }
}

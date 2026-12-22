use super::*;
use std::ffi::c_void;

#[repr(C)]
struct NativePoint {
    x: f64,
    y: f64,
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: *mut c_void) -> NativePoint;
    // A legacy hint used only while awaiting native entry. If unavailable in
    // practice, the serialized local-ownership poll still repairs the cursor.
    #[cfg(not(test))]
    fn CGCursorIsVisible() -> u32; // boolean_t, not C _Bool
    #[cfg(not(test))]
    fn CGWarpMouseCursorPosition(point: NativePoint) -> i32;
    #[cfg(not(test))]
    fn CGEventSourceCreate(state: i32) -> *mut c_void;
    #[cfg(not(test))]
    fn CGEventSourceSetLocalEventsSuppressionInterval(source: *mut c_void, seconds: f64);
    #[cfg(not(test))]
    fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source: *mut c_void,
        filter: u32,
        state: u32,
    );
    #[cfg(not(test))]
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        kind: u32,
        point: NativePoint,
        button: u32,
    ) -> *mut c_void;
    #[cfg(not(test))]
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
    #[cfg(not(test))]
    fn CGGetOnlineDisplayList(limit: u32, displays: *mut u32, count: *mut u32) -> i32;
    #[cfg(not(test))]
    fn CGDisplayIsAsleep(display: u32) -> u32; // boolean_t, not C _Bool
    #[cfg(not(test))]
    fn CGEventPost(tap: u32, event: *mut c_void);
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
}
#[cfg(not(test))]
#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8; // Carbon Boolean
}

/// Whether any connected screen is on.
#[cfg(not(test))]
pub fn screen_lit() -> bool {
    const LIMIT: u32 = 16;
    let mut displays = [0; LIMIT as usize];
    let mut count = 0;
    // SAFETY: the buffer holds LIMIT entries and both pointers outlive the call.
    let status = unsafe { CGGetOnlineDisplayList(LIMIT, displays.as_mut_ptr(), &mut count) };
    status == 0
        && displays[..count.min(LIMIT) as usize]
            .iter()
            // SAFETY: takes a display id by value; unknown ids are allowed.
            .any(|display| unsafe { CGDisplayIsAsleep(*display) } == 0)
}

#[cfg(test)]
thread_local! {
    /// Stands in for the real cursor in tests that move it.
    pub(crate) static TEST_CURSOR: std::cell::Cell<Option<Point>> = const { std::cell::Cell::new(None) };
}

pub fn cursor() -> Result<Point> {
    #[cfg(test)]
    if let Some(point) = TEST_CURSOR.get() {
        return Ok(point);
    }
    unsafe {
        let event = CGEventCreate(std::ptr::null());
        ensure!(!event.is_null(), "无法获取鼠标坐标");
        let p = CGEventGetLocation(event);
        CFRelease(event);
        Ok(Point { x: p.x, y: p.y })
    }
}

#[cfg(not(test))]
pub(crate) fn visible_cursor() -> Result<Option<Point>> {
    if unsafe { CGCursorIsVisible() } != 0 {
        cursor().map(Some)
    } else {
        Ok(None)
    }
}

#[cfg(not(test))]
pub(crate) fn point(point: Point) -> Result<()> {
    ensure!(point.x.is_finite() && point.y.is_finite(), "坐标无效");
    unsafe {
        ensure!(AXIsProcessTrusted() != 0, "需要辅助功能权限才能定位鼠标");
        let native = || NativePoint {
            x: point.x,
            y: point.y,
        };
        let source = CGEventSourceCreate(1); // HID state; preserve held modifiers.
        ensure!(!source.is_null(), "无法创建鼠标事件源");
        // This single movement must never suppress subsequent physical input.
        // Unlike a nil/default source, explicitly permit all local events in
        // both suppression states, with no post-event suppression interval.
        CGEventSourceSetLocalEventsSuppressionInterval(source, 0.0);
        CGEventSourceSetLocalEventsFilterDuringSuppressionState(source, 7, 0);
        CGEventSourceSetLocalEventsFilterDuringSuppressionState(source, 7, 1);
        let result = CGWarpMouseCursorPosition(native());
        if result != 0 {
            CFRelease(source);
            anyhow::bail!("无法定位鼠标：{result}");
        }
        // Create the notification after the warp and explicitly zero raw deltas
        // (kCGMouseEventDeltaX = 4, kCGMouseEventDeltaY = 5). If Deskflow has
        // already left the primary screen when this event reaches its event tap,
        // non-zero synthetic deltas (e.g. +1913px across monitors) would teleport
        // the receiver cursor straight to the far edge.
        let event = CGEventCreateMouseEvent(source, 5, native(), 0);
        CFRelease(source);
        ensure!(!event.is_null(), "无法创建鼠标位置事件");
        CGEventSetIntegerValueField(event, 4, 0);
        CGEventSetIntegerValueField(event, 5, 0);
        CGEventPost(0, event);
        CFRelease(event);
    }
    Ok(())
}

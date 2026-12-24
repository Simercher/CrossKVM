use super::*;
use std::ffi::{c_char, c_void, CString};

/// `DDCSourceTexts` in native/mac-source-popover.m.
#[repr(C)]
struct Texts {
    title: *const c_char,
    description: *const c_char,
    local: *const c_char,
    peer: *const c_char,
    local_name: *const c_char,
    peer_name: *const c_char,
    local_accessibility: *const c_char,
    peer_accessibility: *const c_char,
    status: *const c_char,
    hint: *const c_char,
    later: *const c_char,
    close: *const c_char,
}
unsafe extern "C" {
    fn ddc_source_popover_show(
        item: *mut c_void,
        ticket: u64,
        texts: *const Texts,
        busy: bool,
        error: bool,
        action: extern "C" fn(u64, i32),
    ) -> bool;
    fn ddc_source_popover_hide(ticket: u64);
}
extern "C" fn action(ticket: u64, choice: i32) {
    event(ticket, choice);
}
fn text(value: &str) -> CString {
    CString::new(value.replace('\0', "�")).expect("NULs replaced")
}
pub(super) fn show(app: &tauri::AppHandle, view: View) -> Result<()> {
    let tray = app
        .tray_by_id("main-tray")
        .ok_or_else(|| anyhow::anyhow!("托盘图标不存在"))?;
    tray.with_inner_tray_icon(move |tray| -> Result<()> {
        let item = tray
            .ns_status_item()
            .ok_or_else(|| anyhow::anyhow!("系统托盘控件不可用"))?;
        let (local_name, peer_name) = (&view.local_name, &view.peer_name);
        let title = text(&tr("共用显示器正显示哪台？"));
        let description = text(&tr("请按实际画面选择，让下一次切换方向正确。"));
        let local = text(&tr(&format!("本机：{local_name}")));
        let peer = text(&tr(&format!("另一台：{peer_name}")));
        let local_accessibility = text(&tr(&format!("当前显示本机：{local_name}")));
        let peer_accessibility = text(&tr(&format!("当前显示另一台：{peer_name}")));
        let status = text(&match &view.error {
            Some(error) => tr(error),
            None if view.busy => tr("正在同步画面来源…"),
            None => tr("仅确认来源，不切屏或转移键鼠。"),
        });
        let hint = text(&tr("未确认时，下次切换会再次提醒"));
        let later = text(&tr("稍后确认"));
        let close = text(&tr("关闭提醒"));
        let (local_name, peer_name) = (text(local_name), text(peer_name));
        let texts = Texts {
            title: title.as_ptr(),
            description: description.as_ptr(),
            local: local.as_ptr(),
            peer: peer.as_ptr(),
            local_name: local_name.as_ptr(),
            peer_name: peer_name.as_ptr(),
            local_accessibility: local_accessibility.as_ptr(),
            peer_accessibility: peer_accessibility.as_ptr(),
            status: status.as_ptr(),
            hint: hint.as_ptr(),
            later: later.as_ptr(),
            close: close.as_ptr(),
        };
        let accepted = unsafe {
            ddc_source_popover_show(
                &*item as *const _ as *mut c_void,
                view.ticket,
                &texts,
                view.busy,
                view.error.is_some(),
                action,
            )
        };
        ensure!(accepted, "NSPopover 未能依附托盘图标显示");
        Ok(())
    })?
}
pub(super) fn hide(ticket: u64) {
    unsafe {
        ddc_source_popover_hide(ticket);
    }
}

//! Tray icon, brief notice and system hotkey for the edge lock. The state itself
//! lives in runtime/edge_lock.rs.

use super::*;
use crate::{i18n::pick, runtime::EdgeLockNotice};

const NOTICE_DURATION: Duration = Duration::from_secs(2);
const SHORTCUT_POLL: Duration = Duration::from_millis(250);
const SHORTCUT_RETRY: Duration = Duration::from_secs(30);

static NOTICE_SHOWING: AtomicBool = AtomicBool::new(false);

/// The clipboard notice uses the same place and returns after this one.
pub(super) fn notice_showing() -> bool {
    NOTICE_SHOWING.load(Ordering::Acquire)
}

pub(super) fn label() -> &'static str {
    pick("边界锁定", "Edge Lock")
}

pub(super) fn state_label(locked: bool) -> &'static str {
    if locked {
        pick("边界已锁定", "Edges locked")
    } else {
        pick("边界已解锁", "Edges unlocked")
    }
}

/// Not serialized with other actions: the lock never waits for a switch.
pub(super) async fn set(runtime: &Runtime, locked: bool) -> Result<(), String> {
    let result = runtime.set_edge_lock(locked).await;
    if let Err(error) = &result {
        runtime.log("error", &format!("{error:#}")).await;
    }
    result.map_err(|error| format!("{error:#}"))
}

pub(super) fn toggle_from_tray(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let runtime = app.state::<Arc<Runtime>>();
        if let Err(error) = runtime.toggle_edge_lock().await {
            runtime
                .log("error", &format!("托盘操作失败：{error:#}"))
                .await;
            show(&app);
        }
        // The system flips the check mark itself; put back the real state.
        app.state::<TrayControls>().sync(&runtime.snapshot().await);
    });
}

pub(super) fn start(app: tauri::AppHandle, runtime: Arc<Runtime>) {
    sync_shortcut(app.clone(), runtime.clone());
    let mut updates = runtime.updates.subscribe();
    let mut notices = runtime.edge_lock_notices();
    tauri::async_runtime::spawn(async move {
        let mut icon_locked = false;
        let mut notice_end: Option<tokio::time::Instant> = None;
        loop {
            let snapshot = runtime.snapshot().await;
            if snapshot.edges_locked() != icon_locked {
                icon_locked = !icon_locked;
                set_icon(&app, icon_locked);
                app.state::<TrayControls>().sync(&snapshot);
            }
            tokio::select! {
                _ = runtime.shutdown.cancelled() => break,
                changed = updates.changed() => if changed.is_err() { break },
                changed = notices.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let notice = *notices.borrow_and_update();
                    show_notice(&app, notice);
                    notice_end = Some(tokio::time::Instant::now() + NOTICE_DURATION);
                }
                _ = tokio::time::sleep_until(notice_end.unwrap_or_else(tokio::time::Instant::now)),
                    if notice_end.is_some() =>
                {
                    notice_end = None;
                    NOTICE_SHOWING.store(false, Ordering::Release);
                    clipboard_notice::refresh_locale(&app, &runtime);
                }
            }
        }
    });
}

fn show_notice(app: &tauri::AppHandle, notice: EdgeLockNotice) {
    NOTICE_SHOWING.store(true, Ordering::Release);
    clipboard_notice::show_text(app, state_label(notice.locked));
}

/// Both images are templates, so macOS colors them for the menu bar.
#[cfg(target_os = "macos")]
fn icon_bytes(locked: bool) -> &'static [u8] {
    if locked {
        include_bytes!("../../../resources/icons/trayLockedTemplate@2x.png")
    } else {
        include_bytes!("../../../resources/icons/trayTemplate@2x.png")
    }
}

fn set_icon(app: &tauri::AppHandle, locked: bool) {
    #[cfg(target_os = "macos")]
    if let (Some(tray), Ok(icon)) = (
        app.tray_by_id("main-tray"),
        tauri::image::Image::from_bytes(icon_bytes(locked)),
    ) {
        let _ = tray.set_icon_with_as_template(Some(icon), true);
    }
    // Elsewhere the tooltip and the menu show the state.
    #[cfg(not(target_os = "macos"))]
    let _ = (app, locked);
}

fn sync_shortcut(app: tauri::AppHandle, runtime: Arc<Runtime>) {
    tauri::async_runtime::spawn(async move {
        let mut current = String::new();
        let mut retry = tokio::time::Instant::now();
        let mut interval = tokio::time::interval(SHORTCUT_POLL);
        loop {
            tokio::select! { _ = runtime.shutdown.cancelled() => break, _ = interval.tick() => {} }
            let wanted = runtime.edge_lock_shortcut().await.unwrap_or_default();
            if current != wanted && !current.is_empty() {
                let _ = app.global_shortcut().unregister(current.as_str());
                current.clear();
                retry = tokio::time::Instant::now();
            }
            if wanted.is_empty() || !current.is_empty() || tokio::time::Instant::now() < retry {
                continue;
            }
            let rt = runtime.clone();
            let registration =
                app.global_shortcut()
                    .on_shortcut(wanted.as_str(), move |_, _, event| {
                        if event.state() == ShortcutState::Pressed {
                            tauri::async_runtime::spawn(toggle_from_shortcut(rt.clone()));
                        }
                    });
            match registration {
                Ok(()) => current = wanted,
                Err(error) => {
                    runtime
                        .log(
                            "error",
                            &format!("边界锁定快捷键注册失败，将自动重试：{error}"),
                        )
                        .await;
                    retry = tokio::time::Instant::now() + SHORTCUT_RETRY;
                }
            }
        }
        if !current.is_empty() {
            let _ = app.global_shortcut().unregister(current.as_str());
        }
    });
}

async fn toggle_from_shortcut(runtime: Arc<Runtime>) {
    // An engine that has just started handles the same key press itself.
    if runtime.edge_lock_shortcut().await.is_none() {
        return;
    }
    if let Err(error) = runtime.toggle_edge_lock().await {
        runtime.log("error", &format!("{error:#}")).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_and_menu_follow_the_interface_language() {
        crate::i18n::set_locale("zh-CN");
        assert_eq!(label(), "边界锁定");
        assert_eq!(state_label(true), "边界已锁定");
        assert_eq!(state_label(false), "边界已解锁");
        crate::i18n::set_locale("en");
        assert_eq!(label(), "Edge Lock");
        assert_eq!(state_label(true), "Edges locked");
        assert_eq!(state_label(false), "Edges unlocked");
        crate::i18n::set_locale("zh-CN");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_locked_icon_differs_only_in_shape_so_the_menu_bar_can_color_it() {
        let normal = tauri::image::Image::from_bytes(icon_bytes(false)).unwrap();
        let locked = tauri::image::Image::from_bytes(icon_bytes(true)).unwrap();
        assert_eq!(
            (locked.width(), locked.height()),
            (normal.width(), normal.height())
        );
        assert_ne!(locked.rgba(), normal.rgba());
        let black = |pixel: &[u8]| pixel[3] == 0 || pixel[..3].iter().all(|c| *c == 0);
        assert!(locked.rgba().chunks(4).all(black));
    }
}

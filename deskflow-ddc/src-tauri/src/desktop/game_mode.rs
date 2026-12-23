//! Tray item for Game Mode. Its notice shares the place of the edge lock notice
//! (edge_lock.rs), and its state lives in runtime/edge_lock/game_mode.rs.

use super::*;
use crate::i18n::pick;

pub(super) type Item = CheckMenuItem<tauri::Wry>;

/// Only a Mac can be a provider with Game Mode.
pub(super) fn item(app: &tauri::App) -> tauri::Result<Option<Item>> {
    cfg!(target_os = "macos")
        .then(|| CheckMenuItem::with_id(app, "game-mode", label(), false, false, None::<&str>))
        .transpose()
}

pub(super) fn sync(item: &Item, state: &Snapshot) {
    let _ = item.set_text(label());
    let _ = item.set_checked(state.game_mode);
    let _ = item.set_enabled(state.can_change_game_mode());
}

pub(super) fn label() -> &'static str {
    pick("游戏模式", "Game Mode")
}

pub(super) fn state_label(on: bool) -> &'static str {
    if on {
        pick("游戏模式已开启", "Game Mode on")
    } else {
        pick("游戏模式已关闭", "Game Mode off")
    }
}

/// Not serialized with other actions, like the edge lock.
pub(super) async fn set(runtime: &Runtime, on: bool) -> Result<(), String> {
    let result = runtime.set_game_mode(on).await;
    if let Err(error) = &result {
        runtime.log("error", &format!("{error:#}")).await;
    }
    result.map_err(|error| format!("{error:#}"))
}

pub(super) fn toggle_from_tray(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let runtime = app.state::<Arc<Runtime>>();
        if !runtime.toggle_game_mode_from_tray().await {
            show(&app);
        }
        // The system flips the check mark itself; put back the real state.
        app.state::<TrayControls>().sync(&runtime.snapshot().await);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interface_action_is_accepted_and_is_not_a_serialized_tray_action() {
        assert!(matches!(
            serde_json::from_value(serde_json::json!({"type":"setGameMode","enabled":true})),
            Ok(Action::SetGameMode { enabled: true })
        ));
        assert!(tray_action("game-mode").is_none());
    }
}

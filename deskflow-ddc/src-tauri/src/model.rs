use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unsupported"
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModifierMapping {
    #[default]
    Original,
    Common,
}
impl ModifierMapping {
    pub fn swaps_between(self, source: &str, target: &str) -> bool {
        self == Self::Common
            && ((source == "darwin" && matches!(target, "win32" | "linux"))
                || (target == "darwin" && matches!(source, "win32" | "linux")))
    }
    pub fn receiver_shortcut(self, shortcut: &str, source: &str, target: &str) -> String {
        if !self.swaps_between(source, target) {
            return shortcut.into();
        }
        shortcut
            .split('+')
            .map(|key| match key {
                "control" => "super",
                "super" => "control",
                _ => key,
            })
            .collect::<Vec<_>>()
            .join("+")
    }
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum OperationMode {
    #[default]
    Sharing,
    DisplayOnly,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DisplayMethod {
    #[default]
    Ddc,
    Signal,
    PeerDdc,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub display_method: DisplayMethod,
    /// Native display UUID on macOS; stable logical screen ID on Windows.
    #[serde(default)]
    pub output_id: String,
    #[serde(default)]
    pub mode: OperationMode,
    pub device_name: String,
    pub role: String,
    pub peer_address: String,
    #[serde(default)]
    pub fallback_ips: Vec<std::net::IpAddr>,
    pub control_port: u16,
    pub deskflow_port: u16,
    pub deskflow_path: String,
    pub display_id: String,
    #[serde(default)]
    pub ddc_protocol: crate::ddc::ProtocolChoice,
    #[serde(default)]
    pub ddc_auto_protocol: crate::ddc::InputProtocol,
    pub local_input: Option<u16>,
    pub peer_input: Option<u16>,
    /// Locks or unlocks switching at the screen edge. Used by the provider only.
    #[serde(default = "default_lock_shortcut")]
    pub lock_shortcut: String,
    /// Turns Game Mode on or off. Used by a Mac provider only.
    #[serde(default = "default_game_shortcut")]
    pub game_shortcut: String,
    #[serde(default)]
    pub modifier_mapping: ModifierMapping,
    #[serde(default)]
    pub windows_secure_input: bool,
    pub clipboard: bool,
    pub clipboard_megabytes: u8,
    pub layout_side: String,
    #[serde(deserialize_with = "cross_screen_video")]
    pub cross_screen_video: String,
    pub retained_display_id: String,
    /// How long the pointer must rest on a screen edge before switching.
    /// Used by the provider only and never sent in the app's own peer messages. The
    /// engine forwards it to its client as a global option, which the client ignores.
    #[serde(default = "default_switch_delay_ms")]
    pub switch_delay_ms: u16,
}
fn default_switch_delay_ms() -> u16 {
    300
}
fn default_lock_shortcut() -> String {
    "control+alt+L".into()
}
/// Every hotkey that can be chosen for Game Mode; the first one is the default.
pub(crate) const GAME_SHORTCUTS: [&str; 6] = [
    "control+alt+G",
    "control+alt+shift+G",
    "control+alt+F8",
    "control+alt+F9",
    "control+alt+F10",
    "control+alt+F11",
];
fn default_game_shortcut() -> String {
    GAME_SHORTCUTS[0].into()
}
/// Another Game Mode hotkey for saved settings that use one key for both
/// features. The edge lock keeps its key, because it was there first.
pub(crate) fn free_game_shortcut(lock: Option<&str>, game: Option<&str>) -> Option<&'static str> {
    let game = game.unwrap_or(GAME_SHORTCUTS[0]);
    if lock != Some(game) {
        return None;
    }
    GAME_SHORTCUTS.into_iter().find(|key| *key != game)
}
/// Older settings and v0.5.0 peers may still contain `keep`, which became `follow`.
fn cross_screen_video<'de, D: serde::Deserializer<'de>>(value: D) -> Result<String, D::Error> {
    let video = String::deserialize(value)?;
    Ok(if video == "keep" {
        "follow".into()
    } else {
        video
    })
}
/// Fixed hotkey that locks the Windows receiver's session (runtime/system_control.rs).
const LOCK_PEER_SHORTCUT: &str = "control+alt+shift+L";
impl Default for Config {
    fn default() -> Self {
        Self {
            display_method: DisplayMethod::Ddc,
            output_id: String::new(),
            mode: OperationMode::Sharing,
            device_name: hostname::get()
                .unwrap_or_default()
                .to_string_lossy()
                .chars()
                .take(48)
                .collect(),
            role: "host".into(),
            peer_address: String::new(),
            fallback_ips: vec![],
            // Keep the 0.2 ports separate from the 0.1 application.
            control_port: 49729,
            deskflow_port: 24801,
            deskflow_path: String::new(),
            display_id: String::new(),
            ddc_protocol: Default::default(),
            ddc_auto_protocol: Default::default(),
            local_input: None,
            peer_input: None,
            lock_shortcut: default_lock_shortcut(),
            game_shortcut: default_game_shortcut(),
            modifier_mapping: ModifierMapping::Original,
            windows_secure_input: false,
            clipboard: true,
            clipboard_megabytes: 4,
            layout_side: "off".into(),
            cross_screen_video: "follow".into(),
            retained_display_id: String::new(),
            switch_delay_ms: default_switch_delay_ms(),
        }
    }
}
fn clean(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.contains(['\r', '\n', '\0'])
}
impl Config {
    pub fn input_protocol(&self) -> crate::ddc::InputProtocol {
        self.ddc_protocol.resolve(self.ddc_auto_protocol)
    }
    /// Only the provider of a full sharing session has edges to lock.
    fn uses_edge_lock(&self) -> bool {
        self.role == "host" && self.mode == OperationMode::Sharing
    }
    /// Whether this computer offers Game Mode: only a Mac provider does.
    pub(crate) fn offers_game_mode(&self) -> bool {
        self.uses_edge_lock() && platform() == "darwin"
    }
    /// Only the bundled engine understands the Game Mode command. An external one
    /// would reject its whole configuration.
    pub(crate) fn engine_has_game_mode(&self) -> bool {
        self.deskflow_path.is_empty()
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(clean(&self.output_id, 128), "显示输出标识无效");
        if self.display_method == DisplayMethod::Signal {
            ensure!(
                self.mode == OperationMode::Sharing,
                "自动选源兜底需要两端联网共享"
            );
            ensure!(
                self.cross_screen_video == "manual",
                "自动选源兜底仅允许按钮或托盘菜单切换画面"
            );
        } else if self.display_method == DisplayMethod::PeerDdc {
            ensure!(
                self.mode == OperationMode::Sharing,
                "由对端代理 DDC 切屏仅支持完整共享模式"
            );
        }
        ensure!(
            clean(&self.device_name, 48) && !self.device_name.trim().is_empty(),
            "设备名称无效"
        );
        ensure!(
            ["host", "client"].contains(&self.role.as_str()),
            "键鼠角色无效"
        );
        ensure!(
            clean(&self.peer_address, 253) && !self.peer_address.chars().any(char::is_whitespace),
            "提供端地址无效"
        );
        ensure!(self.fallback_ips.len() <= 8, "备用 IP 最多填写 8 个");
        ensure!(
            self.control_port >= 1024
                && self.deskflow_port >= 1024
                && self.control_port != self.deskflow_port,
            "端口无效或重复"
        );
        ensure!(
            clean(&self.display_id, 512) && clean(&self.deskflow_path, 4096),
            "显示器或引擎路径无效"
        );
        ensure!(
            self.display_method != DisplayMethod::Ddc
                || self.local_input.is_none()
                || self.local_input != self.peer_input,
            "两端输入源不能相同"
        );
        ensure!(
            (1..=32).contains(&self.clipboard_megabytes),
            "剪贴板大小无效"
        );
        ensure!(
            regex::Regex::new(r"^control\+alt\+(shift\+)?([A-Z]|F([1-9]|1[0-7]))$")?
                .is_match(&self.lock_shortcut),
            "边界锁定快捷键格式无效"
        );
        if self.uses_edge_lock() {
            ensure!(
                self.lock_shortcut != LOCK_PEER_SHORTCUT,
                "边界锁定快捷键与锁定 Windows 接收端的快捷键相同，请选择其他组合"
            );
        }
        ensure!(
            GAME_SHORTCUTS.contains(&self.game_shortcut.as_str()),
            "游戏模式快捷键无效"
        );
        ensure!(
            !self.offers_game_mode() || self.lock_shortcut != self.game_shortcut,
            "游戏模式和边界锁定的快捷键不能相同"
        );
        ensure!(
            ["off", "left", "right", "top", "bottom"].contains(&self.layout_side.as_str()),
            "布局无效"
        );
        ensure!(
            ["follow", "manual"].contains(&self.cross_screen_video.as_str()),
            "画面模式无效"
        );
        ensure!(
            self.retained_display_id.len() <= 128
                && self
                    .retained_display_id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "独立屏幕无效"
        );
        ensure!(self.switch_delay_ms <= 2000, "边缘停留时间无效");
        Ok(())
    }
    pub fn ready(&self) -> Result<()> {
        self.validate()?;
        match self.display_method {
            DisplayMethod::Ddc => {
                ensure!(
                    self.input_protocol().supported(platform()),
                    "当前系统暂不支持 input-alt，请选择标准输入控制"
                );
                ensure!(
                    !self.display_id.is_empty()
                        && self.local_input.is_some()
                        && self.peer_input.is_some(),
                    "请先配置显示器和两端输入源"
                );
            }
            DisplayMethod::Signal => {
                ensure!(
                    !self.output_id.is_empty(),
                    "请先配置自动选源使用的本机显示输出"
                );
                ensure!(
                    cfg!(windows) || cfg!(target_os = "macos"),
                    "自动选源兜底暂只支持 macOS 和 Windows"
                );
            }
            DisplayMethod::PeerDdc => {
                ensure!(
                    self.mode == OperationMode::Sharing,
                    "由对端代理 DDC 切屏仅支持完整共享模式"
                );
            }
        }
        ensure!(
            platform() != "unsupported",
            "当前支持 macOS、Windows 和 Ubuntu Linux"
        );
        ensure!(
            !(platform() == "win32"
                && self.uses_edge_lock()
                && self.lock_shortcut.ends_with("F12")),
            "F12 是 Windows 保留键，请选择其他组合"
        );
        Ok(())
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pin {
    pub id: uuid::Uuid,
    pub fingerprint: String,
}
/// No hotkey switches between the computers any more, but v0.5.0 rejects an
/// identity without a valid one.
pub const PEER_SHORTCUT: &str = "control+alt+F10";
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    #[serde(default)]
    pub display_method: DisplayMethod,
    #[serde(default)]
    pub output_protocol: u8,
    #[serde(default)]
    pub file_protocol: u8,
    #[serde(default)]
    pub clipboard_file_protocol: u8,
    #[serde(default)]
    pub lock_control: bool,
    #[serde(default)]
    pub app_version: String,
    pub id: uuid::Uuid,
    pub name: String,
    pub platform: String,
    pub fingerprint: String,
    pub role: String,
    pub local_input: u16,
    pub peer_input: u16,
    /// Only for v0.5.0 peers: always `PEER_SHORTCUT` here, and unused when received.
    pub shortcut: String,
    #[serde(default)]
    pub modifier_mapping: ModifierMapping,
    pub clipboard: bool,
    pub clipboard_megabytes: u8,
    pub deskflow_port: u16,
    pub layout_version: u8,
    pub layout_side: String,
    #[serde(deserialize_with = "cross_screen_video")]
    pub cross_screen_video: String,
    pub retained_display: bool,
}
impl Identity {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.app_version.len() <= 64
                && self
                    .app_version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c)),
            "对端应用版本无效"
        );
        ensure!(
            self.app_version == env!("CARGO_PKG_VERSION"),
            "两端应用版本不一致（本机 {}，对端 {}），已阻止启动键鼠引擎；请先停止两端共享并更新到相同版本",
            env!("CARGO_PKG_VERSION"),
            if self.app_version.is_empty() { "旧版，未提供版本号" } else { &self.app_version }
        );
        ensure!(
            ["darwin", "win32", "linux"].contains(&self.platform.as_str())
                && ["host", "client"].contains(&self.role.as_str()),
            "对端平台或角色无效"
        );
        ensure!(
            self.layout_version == 1 && valid_fingerprint(&self.fingerprint),
            "对端协议或证书身份无效"
        );
        ensure!(
            self.display_method != DisplayMethod::Signal
                || self.output_protocol == crate::output_guard::PROTOCOL,
            "对端自动选源协议无效"
        );
        let c = Config {
            display_method: self.display_method,
            device_name: self.name.clone(),
            role: self.role.clone(),
            local_input: Some(self.local_input),
            peer_input: Some(self.peer_input),
            modifier_mapping: self.modifier_mapping,
            clipboard_megabytes: self.clipboard_megabytes,
            deskflow_port: self.deskflow_port,
            layout_side: self.layout_side.clone(),
            cross_screen_video: self.cross_screen_video.clone(),
            ..Config::default()
        };
        c.validate()
    }
}
pub fn valid_fingerprint(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_config_defaults_to_original_modifiers_and_rejects_unknown_modes() {
        let mut config = serde_json::to_value(Config::default()).unwrap();
        config.as_object_mut().unwrap().remove("modifierMapping");
        let decoded: Config = serde_json::from_value(config.clone()).unwrap();
        assert_eq!(decoded.modifier_mapping, ModifierMapping::Original);
        config["modifierMapping"] = "common".into();
        let decoded: Config = serde_json::from_value(config.clone()).unwrap();
        assert_eq!(decoded.modifier_mapping, ModifierMapping::Common);
        config["modifierMapping"] = "invalid".into();
        assert!(serde_json::from_value::<Config>(config).is_err());
    }
    #[test]
    fn edge_dwell_defaults_to_300_ms_and_is_limited_to_two_seconds() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        assert_eq!(value["switchDelayMs"], 300);
        value.as_object_mut().unwrap().remove("switchDelayMs");
        let mut config: Config = serde_json::from_value(value).unwrap();
        assert_eq!(config.switch_delay_ms, 300);
        for (delay, valid) in [(0, true), (2000, true), (2001, false)] {
            config.switch_delay_ms = delay;
            assert_eq!(config.validate().is_ok(), valid, "{delay}");
        }
    }
    #[test]
    fn edge_lock_shortcut_defaults_for_old_profiles_and_follows_the_shortcut_rules() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("lockShortcut");
        let old: Config = serde_json::from_value(value).unwrap();
        assert_eq!(old.lock_shortcut, "control+alt+L");
        let error = |role: &str, lock_shortcut: &str| {
            Config {
                role: role.into(),
                lock_shortcut: lock_shortcut.into(),
                ..Config::default()
            }
            .validate()
            .err()
            .map(|e| e.to_string())
        };
        for valid in ["control+alt+L", "control+alt+shift+K", "control+alt+F8"] {
            assert_eq!(error("host", valid), None, "{valid}");
        }
        for invalid in [
            "",
            "L",
            "alt+L",
            "control+alt+l",
            "control+alt+F20",
            "control+alt+L\nx",
        ] {
            assert_eq!(
                error("host", invalid).as_deref(),
                Some("边界锁定快捷键格式无效"),
                "{invalid}"
            );
        }
        // Free since no hotkey switches between the computers.
        assert_eq!(error("host", "control+alt+F10"), None);
        assert_eq!(
            error("host", "control+alt+shift+L").as_deref(),
            Some("边界锁定快捷键与锁定 Windows 接收端的快捷键相同，请选择其他组合")
        );
        // A receiver does not use its lock hotkey, so it must never keep its
        // engine from starting.
        assert_eq!(error("client", "control+alt+shift+L"), None);
        // Display-only switching has no edges to lock and hides this hotkey.
        for unused in ["control+alt+shift+L", "control+alt+F12"] {
            let c = Config {
                mode: OperationMode::DisplayOnly,
                lock_shortcut: unused.into(),
                ..Config::default()
            };
            assert!(c.validate().is_ok(), "{unused}");
        }
    }
    #[test]
    fn game_mode_shortcut_defaults_for_old_profiles_and_never_equals_the_edge_lock_one() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("gameShortcut");
        let old: Config = serde_json::from_value(value).unwrap();
        assert_eq!(old.game_shortcut, "control+alt+G");
        let error = |role: &str, lock: &str, game: &str| {
            Config {
                role: role.into(),
                lock_shortcut: lock.into(),
                game_shortcut: game.into(),
                ..Config::default()
            }
            .validate()
            .err()
            .map(|e| e.to_string())
        };
        for game in GAME_SHORTCUTS {
            assert_eq!(error("host", "control+alt+L", game), None, "{game}");
        }
        for invalid in ["", "control+alt+L", "control+alt+F12", "control+alt+G\nx"] {
            assert_eq!(
                error("host", "control+alt+K", invalid).as_deref(),
                Some("游戏模式快捷键无效"),
                "{invalid}"
            );
        }
        let same = |role| error(role, "control+alt+F9", "control+alt+F9");
        // Only a Mac that provides the input uses both.
        let expected = (platform() == "darwin").then_some("游戏模式和边界锁定的快捷键不能相同");
        assert_eq!(same("host").as_deref(), expected);
        assert_eq!(same("client"), None);
    }
    /// What v0.5.0 requires of an identity: it has no default for these fields,
    /// and it checks the two values below.
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    #[allow(dead_code)]
    struct IdentityV050 {
        #[serde(default)]
        display_method: DisplayMethod,
        #[serde(default)]
        output_protocol: u8,
        #[serde(default)]
        file_protocol: u8,
        #[serde(default)]
        clipboard_file_protocol: u8,
        #[serde(default)]
        lock_control: bool,
        #[serde(default)]
        app_version: String,
        id: uuid::Uuid,
        name: String,
        platform: String,
        fingerprint: String,
        role: String,
        local_input: u16,
        peer_input: u16,
        shortcut: String,
        #[serde(default)]
        modifier_mapping: ModifierMapping,
        clipboard: bool,
        clipboard_megabytes: u8,
        deskflow_port: u16,
        layout_version: u8,
        layout_side: String,
        cross_screen_video: String,
        retained_display: bool,
    }
    fn identity_from_v050(video: &str) -> serde_json::Value {
        serde_json::json!({
            "displayMethod": "ddc", "outputProtocol": 1, "fileProtocol": 1,
            "clipboardFileProtocol": 1, "lockControl": true,
            "appVersion": env!("CARGO_PKG_VERSION"), "id": uuid::Uuid::new_v4(),
            "name": "PC", "platform": "win32", "fingerprint": "a".repeat(64),
            "role": "client", "localInput": 15, "peerInput": 17,
            "shortcut": "control+alt+F9", "modifierMapping": "original",
            "clipboard": true, "clipboardMegabytes": 4, "deskflowPort": 24801,
            "layoutVersion": 1, "layoutSide": "left", "crossScreenVideo": video,
            "retainedDisplay": true,
        })
    }
    #[test]
    fn a_v050_peer_is_understood_and_understands_what_it_gets_back() {
        for (sent, kept) in [
            ("keep", "follow"),
            ("follow", "follow"),
            ("manual", "manual"),
        ] {
            let received = identity_from_v050(sent);
            let identity: Identity = serde_json::from_value(received.clone()).unwrap();
            identity.validate().unwrap();
            assert_eq!(identity.cross_screen_video, kept);
            let answer = serde_json::to_value(&identity).unwrap();
            let keys = |value: &serde_json::Value| {
                let object = value.as_object().unwrap();
                object.keys().cloned().collect::<Vec<_>>()
            };
            assert_eq!(keys(&answer), keys(&received));
            let old: IdentityV050 = serde_json::from_value(answer).unwrap();
            assert_eq!(old.shortcut, "control+alt+F9");
            assert!(["manual", "keep", "follow"].contains(&old.cross_screen_video.as_str()));
        }
        let unknown = serde_json::from_value::<Identity>(identity_from_v050("other")).unwrap();
        assert!(unknown.validate().is_err());
    }
    #[test]
    fn edges_switch_the_picture_by_default_and_keep_is_read_as_follow() {
        assert_eq!(Config::default().cross_screen_video, "follow");
        let mut value = serde_json::to_value(Config::default()).unwrap();
        for (saved, loaded) in [("keep", "follow"), ("manual", "manual")] {
            value["crossScreenVideo"] = saved.into();
            let config: Config = serde_json::from_value(value.clone()).unwrap();
            config.validate().unwrap();
            assert_eq!(config.cross_screen_video, loaded);
        }
        let keep = Config {
            cross_screen_video: "keep".into(),
            ..Config::default()
        };
        assert!(keep.validate().is_err());
    }
    #[test]
    fn old_profiles_keep_full_sharing_and_unknown_operation_modes_are_rejected() {
        let mut value = serde_json::to_value(Config::default()).unwrap();
        value.as_object_mut().unwrap().remove("mode");
        assert_eq!(
            serde_json::from_value::<Config>(value.clone())
                .unwrap()
                .mode,
            OperationMode::Sharing
        );
        value["mode"] = "display-only".into();
        assert_eq!(
            serde_json::from_value::<Config>(value.clone())
                .unwrap()
                .mode,
            OperationMode::DisplayOnly
        );
        value["mode"] = "other".into();
        assert!(serde_json::from_value::<Config>(value).is_err());
    }
    #[test]
    fn receiver_registers_the_translated_shortcut_in_both_directions() {
        for (source, target) in [
            ("darwin", "win32"),
            ("win32", "darwin"),
            ("darwin", "linux"),
            ("linux", "darwin"),
        ] {
            assert_eq!(
                ModifierMapping::Common.receiver_shortcut("control+alt+shift+F10", source, target),
                "super+alt+shift+F10"
            );
            assert_eq!(
                ModifierMapping::Original.receiver_shortcut("control+alt+F10", source, target),
                "control+alt+F10"
            );
        }
        for system in ["darwin", "win32", "linux"] {
            assert_eq!(
                ModifierMapping::Common.receiver_shortcut("control+alt+F10", system, system),
                "control+alt+F10"
            );
        }
    }
    #[test]
    fn windows_and_linux_keep_control_and_super_even_in_common_mode() {
        assert!(!ModifierMapping::Common.swaps_between("win32", "linux"));
        assert!(!ModifierMapping::Common.swaps_between("linux", "win32"));
    }
    #[test]
    fn rejects_injection_and_collision() {
        let mut c = Config::default();
        c.peer_address = "pc\n[security]".into();
        assert!(c.validate().is_err());
        c.peer_address = "pc.local".into();
        c.control_port = c.deskflow_port;
        assert!(c.validate().is_err());
    }
    #[test]
    fn accepts_hostname_and_ip_fallback() {
        let c = Config {
            peer_address: "pc.local".into(),
            fallback_ips: vec!["192.168.1.5".parse().unwrap()],
            ..Config::default()
        };
        c.validate().unwrap();
    }
    #[test]
    fn peer_ddc_serializes_kebab_case_and_validates_ready_by_mode() {
        assert_eq!(
            serde_json::to_value(DisplayMethod::PeerDdc).unwrap(),
            serde_json::json!("peer-ddc")
        );
        let sharing = Config {
            display_method: DisplayMethod::PeerDdc,
            mode: OperationMode::Sharing,
            display_id: String::new(),
            local_input: None,
            peer_input: None,
            output_id: String::new(),
            ..Config::default()
        };
        sharing.ready().unwrap();

        let display_only = Config {
            display_method: DisplayMethod::PeerDdc,
            mode: OperationMode::DisplayOnly,
            ..sharing
        };
        let err = display_only.ready().unwrap_err().to_string();
        assert!(err.contains("完整共享"), "unexpected error: {err}");
    }
}

use crate::{
    model::{Config, Pin},
    protocol::{new_pairing, pairing_key},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Stored {
    pub version: u32,
    pub id: Uuid,
    pub config: Config,
    #[serde(default)]
    pub ddc_profiles: Vec<crate::ddc::Profile>,
    #[serde(default)]
    pub startup: crate::startup::Preferences,
    pub trusted_peer: Option<Pin>,
    #[serde(default)]
    pub last_verified_address: Option<std::net::IpAddr>,
}
pub struct Store {
    pub directory: PathBuf,
    pub value: Stored,
    pub pairing: String,
}
/// Adapts a saved `config` object of an older version. `keep` is mapped by `Config`.
fn upgrade_config(config: &mut serde_json::Value) {
    let Some(config) = config.as_object_mut() else {
        return;
    };
    // The hotkey that switched between the computers was removed.
    config.remove("shortcut");
    if let Some(free) = crate::model::free_game_shortcut(
        config.get("lockShortcut").and_then(|key| key.as_str()),
        config.get("gameShortcut").and_then(|key| key.as_str()),
    ) {
        config.insert("gameShortcut".into(), free.into());
    }
    if !config.contains_key("crossScreenVideo") {
        // Signal Switch works only while edges hand over the input alone.
        let signal = config.get("displayMethod").is_some_and(|m| m == "signal");
        let video = if signal {
            "manual".into()
        } else {
            Config::default().cross_screen_video
        };
        config.insert("crossScreenVideo".into(), video.into());
    }
}
fn decode_settings(bytes: &[u8]) -> Result<Stored> {
    const DAMAGED: &str = "配置损坏；未覆盖原文件";
    let mut raw: serde_json::Value = serde_json::from_slice(bytes).context(DAMAGED)?;
    if let Some(settings) = raw.as_object_mut() {
        // The edge lock was remembered before.
        settings.remove("edgeLocked");
    }
    if let Some(config) = raw.get_mut("config") {
        upgrade_config(config);
    }
    let mut value: Stored = serde_json::from_value(raw).context(DAMAGED)?;
    ensure!([2, 3].contains(&value.version), "配置版本不支持");
    value.config.validate()?;
    ensure!(
        value.ddc_profiles.len() <= 24
            && value.ddc_profiles.iter().all(|p| !p.identity.is_empty()
                && p.identity.len() <= 512
                && !p.identity.contains(['\n', '\r', '\0'])
                && p.name.len() <= 512
                && ["darwin", "win32", "linux"].contains(&p.platform.as_str())
                && p.local_input != p.peer_input),
        "显示器历史配置无效；未覆盖原文件"
    );
    value.version = 3;
    Ok(value)
}
fn prepare_identity(directory: &Path, value: &Stored) -> Result<()> {
    if !directory.join("identity.pem").exists() {
        ensure!(
            value.trusted_peer.is_none() && value.last_verified_address.is_none(),
            "已配对设备的引擎身份文件缺失，未生成新身份；请恢复应用配置备份"
        );
    }
    crate::engine::identity(directory)?;
    Ok(())
}
impl Store {
    pub fn load(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(&directory)?;
        let file = directory.join("settings.json");
        let value = match fs::read(&file) {
            Ok(bytes) => {
                let value = decode_settings(&bytes)?;
                let old: serde_json::Value = serde_json::from_slice(&bytes)?;
                if old["version"] == 2 {
                    atomic_write(
                        &directory.join(format!("settings-before-v3-{}.json", Uuid::new_v4())),
                        &bytes,
                    )?;
                }
                value
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Stored {
                version: 3,
                ddc_profiles: vec![],
                startup: crate::startup::Preferences::default(),
                id: Uuid::new_v4(),
                config: Config::default(),
                trusted_peer: None,
                last_verified_address: None,
            },
            Err(e) => return Err(e.into()),
        };
        // Commit the engine identity before credentials/settings. A crash on the
        // first launch can then be retried without leaving an unusable profile.
        // Older interrupted, never-paired profiles can safely finish this step.
        prepare_identity(&directory, &value)?;
        let vault = keyring::Entry::new("app.deskflow-ddc.preview", &value.id.to_string())?;
        let pairing = match vault.get_password() {
            Ok(code) => {
                pairing_key(&code)?;
                code
            }
            Err(keyring::Error::NoEntry) => {
                ensure!(!file.exists(), "配对密钥不可用；未生成新身份或覆盖旧配置");
                let code = new_pairing();
                vault.set_password(&code).context("无法保存系统配对凭据；Ubuntu 请确认已登录桌面且 GNOME Keyring / Secret Service 已解锁")?;
                code
            }
            Err(e) => return Err(e).context("无法读取系统配对凭据"),
        };
        let s = Self {
            directory,
            value,
            pairing,
        };
        s.save()?;
        Ok(s)
    }
    pub fn save(&self) -> Result<()> {
        self.value.config.validate()?;
        atomic_write(
            &self.directory.join("settings.json"),
            &serde_json::to_vec_pretty(&self.value)?,
        )
    }
    pub fn set_pairing(&mut self, code: String) -> Result<()> {
        pairing_key(&code)?;
        let vault = keyring::Entry::new("app.deskflow-ddc.preview", &self.value.id.to_string())?;
        let previous = self.value.clone();
        let old_code = self.pairing.clone();
        vault.set_password(&code)?;
        self.pairing = code;
        self.value.trusted_peer = None;
        self.value.last_verified_address = None;
        if let Err(error) = self.save() {
            self.value = previous;
            self.pairing = old_code.clone();
            vault
                .set_password(&old_code)
                .context("配置写入与配对凭据回滚均失败，请恢复配置备份")?;
            return Err(error);
        }
        Ok(())
    }
    /// Read settings only. Electron safeStorage ciphertext is never treated as plaintext.
    pub fn import_legacy_config(&mut self, file: &Path) -> Result<()> {
        let bytes = fs::read(file)?;
        ensure!(bytes.len() < 256 * 1024, "配置文件过大");
        let disk: serde_json::Value = serde_json::from_slice(&bytes)?;
        let mut config = disk["config"].clone();
        upgrade_config(&mut config);
        let c: Config = serde_json::from_value(config).context("旧配置格式无效")?;
        c.validate()?;
        let backup = self
            .directory
            .join(format!("settings-before-import-{}.json", Uuid::new_v4()));
        atomic_write(&backup, &serde_json::to_vec_pretty(&self.value)?)?;
        let old = self.value.clone();
        self.value.config = c;
        self.value.trusted_peer = None;
        self.value.last_verified_address = None;
        if let Err(e) = self.save() {
            self.value = old;
            return Err(e);
        }
        Ok(())
    }
}
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("保存路径无效")?;
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".save-{}.tmp", Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        #[cfg(not(target_os = "windows"))]
        fs::rename(&temp, path)?;
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::ffi::OsStrExt;
            #[link(name = "kernel32")]
            unsafe extern "system" {
                fn MoveFileExW(a: *const u16, b: *const u16, flags: u32) -> i32;
            }
            let a: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
            let b: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            ensure!(
                unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0x1 | 0x8) } != 0,
                "原子保存配置失败：{}",
                std::io::Error::last_os_error()
            );
        }
        Ok(())
    })();
    if temp.exists() {
        let _ = fs::remove_file(temp);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn unpaired() -> Stored {
        Stored {
            version: 3,
            ddc_profiles: vec![],
            startup: crate::startup::Preferences::default(),
            id: Uuid::new_v4(),
            config: Config::default(),
            trusted_peer: None,
            last_verified_address: None,
        }
    }
    #[test]
    fn legacy_settings_keep_startup_opted_out() {
        let mut old = serde_json::to_value(unpaired()).unwrap();
        old.as_object_mut().unwrap().remove("startup");
        old.as_object_mut().unwrap().remove("ddcProfiles");
        old["config"].as_object_mut().unwrap().remove("ddcProtocol");
        old["config"]
            .as_object_mut()
            .unwrap()
            .remove("ddcAutoProtocol");
        let restored = decode_settings(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(restored.startup, crate::startup::Preferences::default());
        assert_eq!(
            restored.config.input_protocol(),
            crate::ddc::InputProtocol::Standard
        );
        assert!(restored.ddc_profiles.is_empty());
    }
    #[test]
    fn completes_old_interrupted_initialization_without_changing_settings() {
        let dir = tempfile::tempdir().unwrap();
        let value = unpaired();
        let bytes = serde_json::to_vec(&value).unwrap();
        let settings = dir.path().join("settings.json");
        // v0.2.0 could save these settings before writing the first certificate.
        fs::write(&settings, &bytes).unwrap();
        prepare_identity(dir.path(), &decode_settings(&bytes).unwrap()).unwrap();
        let fingerprint = crate::engine::identity(dir.path()).unwrap();
        prepare_identity(dir.path(), &value).unwrap();
        assert_eq!(crate::engine::identity(dir.path()).unwrap(), fingerprint);
        assert_eq!(fs::read(settings).unwrap(), bytes);
    }
    #[test]
    fn identity_failure_can_retry_without_committing_settings() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("identity.pem");
        fs::create_dir(&identity).unwrap();
        let value = unpaired();
        assert!(prepare_identity(dir.path(), &value).is_err());
        assert!(!dir.path().join("settings.json").exists());
        fs::remove_dir(identity).unwrap();
        prepare_identity(dir.path(), &value).unwrap();
        assert!(dir.path().join("identity.pem").is_file());
        assert!(!dir.path().join("settings.json").exists());
    }
    #[test]
    fn missing_identity_with_any_pairing_history_is_never_regenerated() {
        for pinned in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let mut value = unpaired();
            if pinned {
                value.trusted_peer = Some(Pin {
                    id: Uuid::new_v4(),
                    fingerprint: "a".repeat(64),
                });
            } else {
                value.last_verified_address = Some("192.168.1.8".parse().unwrap());
            }
            let bytes = serde_json::to_vec(&value).unwrap();
            fs::write(dir.path().join("settings.json"), &bytes).unwrap();
            assert!(prepare_identity(dir.path(), &value).is_err());
            assert!(!dir.path().join("identity.pem").exists());
            assert_eq!(fs::read(dir.path().join("settings.json")).unwrap(), bytes);
        }
    }
    #[test]
    fn corrupt_existing_identity_is_preserved_even_when_unpaired() {
        let dir = tempfile::tempdir().unwrap();
        let identity = dir.path().join("identity.pem");
        fs::write(&identity, "incomplete certificate").unwrap();
        assert!(prepare_identity(dir.path(), &unpaired()).is_err());
        assert_eq!(
            fs::read_to_string(identity).unwrap(),
            "incomplete certificate"
        );
    }
    #[test]
    fn save_replaces_without_partial_files() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        for i in 0..20 {
            atomic_write(&p, format!("{{\"value\":{i}}}").as_bytes()).unwrap();
            let v: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
            assert_eq!(v["value"], i);
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
    #[test]
    fn settings_without_the_edge_lock_shortcut_load_with_the_default_one() {
        let mut old = serde_json::to_value(unpaired()).unwrap();
        old["config"]
            .as_object_mut()
            .unwrap()
            .remove("lockShortcut");
        let restored = decode_settings(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(restored.config.lock_shortcut, "control+alt+L");
    }
    #[test]
    fn a_remembered_edge_lock_is_dropped_but_other_unknown_settings_are_refused() {
        for locked in [true, false] {
            let mut old = older_settings();
            old["edgeLocked"] = locked.into();
            assert!(decoded(&old).get("edgeLocked").is_none());
        }
        let mut unknown = older_settings();
        unknown["surprise"] = true.into();
        assert!(decode_settings(&serde_json::to_vec(&unknown).unwrap()).is_err());
    }
    #[test]
    fn a_saved_edge_lock_hotkey_stays_and_game_mode_takes_a_free_one() {
        for (lock, saved, loaded) in [
            ("control+alt+F9", None, "control+alt+G"),
            ("control+alt+F9", Some("control+alt+F10"), "control+alt+F10"),
            ("control+alt+F9", Some("control+alt+F9"), "control+alt+G"),
            // Never offered, but the hotkey format allows it.
            ("control+alt+G", None, "control+alt+shift+G"),
        ] {
            let mut old = older_settings();
            old["config"]["lockShortcut"] = lock.into();
            if let Some(saved) = saved {
                old["config"]["gameShortcut"] = saved.into();
            }
            let config = &decoded(&old)["config"];
            assert_eq!(config["lockShortcut"], lock);
            assert_eq!(config["gameShortcut"], loaded, "{lock}/{saved:?}");
        }
    }
    #[test]
    fn legacy_import_never_writes_source_or_copies_secret() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("legacy.json");
        let bytes = serde_json::to_vec(&serde_json::json!({"config":Config::default(),"secretEncrypted":true,"secret":"unreadable"})).unwrap();
        fs::write(&legacy, &bytes).unwrap();
        let mut store = Store {
            directory: dir.path().join("new"),
            value: Stored {
                version: 3,
                ddc_profiles: vec![],
                startup: crate::startup::Preferences::default(),
                id: Uuid::new_v4(),
                config: Config::default(),
                trusted_peer: None,
                last_verified_address: None,
            },
            pairing: new_pairing(),
        };
        store.import_legacy_config(&legacy).unwrap();
        assert_eq!(fs::read(&legacy).unwrap(), bytes);
        assert!(!fs::read_to_string(store.directory.join("settings.json"))
            .unwrap()
            .contains("unreadable"));
    }
    /// A made-up profile from before the switch hotkey and `keep` were removed.
    fn older_settings() -> serde_json::Value {
        serde_json::json!({
            "version": 3, "id": Uuid::new_v4(),
            "config": {
                "displayMethod": "ddc", "outputId": "", "mode": "sharing",
                "deviceName": "Desk", "role": "host", "peerAddress": "pc.local",
                "fallbackIps": ["192.0.2.7"], "controlPort": 50001, "deskflowPort": 50002,
                "deskflowPath": "", "displayId": "display", "ddcProtocol": "auto",
                "ddcAutoProtocol": "standard", "localInput": 17, "peerInput": 15,
                "shortcut": "control+alt+shift+F9", "lockShortcut": "control+alt+K",
                "modifierMapping": "common", "windowsSecureInput": true, "clipboard": false,
                "clipboardMegabytes": 9, "layoutSide": "left", "crossScreenVideo": "manual",
                "retainedDisplayId": "internal", "switchDelayMs": 700,
            },
            "ddcProfiles": [],
            "trustedPeer": {"id": Uuid::new_v4(), "fingerprint": "a".repeat(64)},
            "lastVerifiedAddress": "192.0.2.8", "edgeLocked": true,
        })
    }
    fn decoded(value: &serde_json::Value) -> serde_json::Value {
        let settings = decode_settings(&serde_json::to_vec(value).unwrap()).unwrap();
        serde_json::to_value(settings).unwrap()
    }
    #[test]
    fn settings_with_the_removed_switch_hotkey_load_with_everything_else_unchanged() {
        for version in [2, 3] {
            // A value that was never valid cannot stop the settings from loading.
            for shortcut in ["control+alt+shift+F9", "unknown"] {
                let mut old = older_settings();
                old["version"] = version.into();
                old["config"]["shortcut"] = shortcut.into();
                let loaded = decoded(&old);
                let mut expected = old.clone();
                expected["version"] = 3.into();
                expected.as_object_mut().unwrap().remove("edgeLocked");
                expected["config"]
                    .as_object_mut()
                    .unwrap()
                    .remove("shortcut");
                expected["config"]["gameShortcut"] = "control+alt+G".into();
                expected["startup"] = loaded["startup"].clone();
                assert_eq!(loaded, expected);
                assert_eq!(decoded(&loaded), loaded);
            }
        }
        let mut unknown = older_settings();
        unknown["config"]["surprise"] = true.into();
        assert!(decode_settings(&serde_json::to_vec(&unknown).unwrap()).is_err());
    }
    #[test]
    fn settings_get_the_default_picture_mode_unless_input_only_was_saved_or_is_required() {
        for version in [2, 3] {
            for (saved, method, loaded) in [
                (Some("keep"), "ddc", "follow"),
                (Some("follow"), "ddc", "follow"),
                (Some("manual"), "ddc", "manual"),
                (None, "ddc", "follow"),
                (None, "peer-ddc", "follow"),
                (Some("manual"), "signal", "manual"),
                (None, "signal", "manual"),
            ] {
                let mut old = older_settings();
                old["version"] = version.into();
                let config = old["config"].as_object_mut().unwrap();
                config.insert("displayMethod".into(), method.into());
                match saved {
                    Some(video) => config.insert("crossScreenVideo".into(), video.into()),
                    None => config.remove("crossScreenVideo"),
                };
                assert_eq!(
                    decoded(&old)["config"]["crossScreenVideo"],
                    loaded,
                    "{version}/{saved:?}/{method}"
                );
            }
        }
    }
    #[test]
    fn imported_settings_follow_the_same_rules_as_saved_ones() {
        let dir = tempfile::tempdir().unwrap();
        for (saved, loaded) in [("keep", "follow"), ("manual", "manual")] {
            let mut old = older_settings();
            old["config"]["crossScreenVideo"] = saved.into();
            let file = dir.path().join("legacy.json");
            fs::write(&file, serde_json::to_vec(&old).unwrap()).unwrap();
            let mut store = Store {
                directory: dir.path().join("new"),
                value: unpaired(),
                pairing: new_pairing(),
            };
            store.import_legacy_config(&file).unwrap();
            assert_eq!(store.value.config.cross_screen_video, loaded);
            assert_eq!(store.value.config.lock_shortcut, "control+alt+K");
            assert_eq!(store.value.config.switch_delay_ms, 700);
        }
    }
}

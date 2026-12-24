# 螢幕訊號來源切換相容性清單

整理社群實測過的螢幕切換協定、輸入源數值與避坑指南。

> **回報你的螢幕**：[到原專案 Fantasy1316/deskflow-ddc 填寫螢幕相容性回報](https://github.com/Fantasy1316/deskflow-ddc/issues/new?template=monitor-compatibility.yml)

---

## 1. 各品牌通用規律速查

| 品牌 | 優先協定 | 必調的 OSD 選項 | 常見注意事項 |
| :--- | :--- | :--- | :--- |
| **Dell（戴爾）** | 標準 `VCP 0x60` | 開啟 `DDC/CI`；使用 DDC 時關閉 `Auto-Select` | USB-C 常對應到 `27 (0x1B)` 或 `15 (0x0F)`。測試時先結束 Dell Display Manager。 |
| **LG** | 標準 `VCP 0x60`，macOS 上可能要用 `input-alt (0xF4)` | 開啟 `DDC/CI`；關閉 `Deep Sleep`／`Smart Energy Saving` | 許多 UltraGear、UltraFine、27UP、32UN 型號在 Mac 上要用 `input-alt`（`144/145/208/209/210`），在 Windows 上用標準的 `0x60`。測試時先結束 LG OnScreen Control。 |
| **Samsung（三星）** | 標準 `VCP 0x60`，不行時改用 Signal Switch 或混合使用 | 開啟 `DDC/CI`；純 DDC 時關閉 `Auto Source Switch+`（Signal Switch 或混合使用時要開啟） | 部分 Odyssey、Smart Monitor 型號在未顯示的輸入端不理會 DDC，或韌體沒有開放 `0x60`，請改用**混合使用**或 **Signal Switch**。 |
| **BenQ（明基）** | 標準 `VCP 0x60` | 開啟 `DDC/CI`；關閉 `Auto Power Off` | 用 USB-C 或 DP 線直接連接通常沒有問題。 |
| **ASUS（華碩）與 MSI（微星）** | 標準 `VCP 0x60` | 開啟 `DDC/CI`；關閉 `Deep Sleep` | 部分電競螢幕會拒絕未顯示的輸入端送來的 DDC 指令，兩個方向都要測試，必要時改用**混合使用**。 |
| **AOC／Philips（飛利浦）** | 標準 `VCP 0x60` | 開啟 `DDC/CI` | 大多遵循標準 MCCS 代碼（`15/16/17/18/27`）。 |
| **Apple Studio Display／Pro Display XDR** | ❌ 不支援切換輸入 | 無 | 只有一個 Thunderbolt 影像輸入。仍可在兩台電腦之間共用鍵盤、滑鼠、剪貼簿與檔案，但無法切換螢幕訊號來源。 |

### 線材與連接埠

- **Apple Silicon Mac（M1／M2／M3／M4）**：優先使用 **USB-C／Thunderbolt 轉 DisplayPort 直連線**。部分機型的內建 HDMI 埠或擴充座會擋掉 DDC 通道。如果只有一端無法使用 DDC，可以用**混合使用**（Mac 端選 Signal Switch，Windows 端選 DDC）。
- **Windows**：避免使用被動轉接頭、廉價擴充座和實體 KVM。測試前先結束 Monitorian、Twinkle Tray、ClickMonitorDDC 與螢幕原廠的控制軟體。
- **Linux（Ubuntu）**：安裝 `ddcutil`、載入 `i2c-dev` 核心模組，把目前使用者加入 `i2c` 群組後重新登入。

---

## 2. 實測過的螢幕

狀態說明：

- `✅ 雙向`：兩端都能用 DDC 切換
- `⚠️ 混合／Signal`：要用混合使用（一端 DDC、一端 Signal Switch）或兩端都用 Signal Switch
- `❌ 不支援`：螢幕只有單一輸入，或韌體完全不支援切換

| 螢幕型號 | 系統組合 | 連接埠與線材 | 切換方式與協定 | 實測數值 | 狀態 | 備註 |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| *尚無社群回報，歡迎用上方連結提交* | — | — | — | — | — | 在 App 內按「開始偵測」可以讀取螢幕回報的能力與目前輸入值 |

---

## 3. 常見 VCP 輸入源代碼

### 標準 `VCP 0x60`

| 連接埠 | 十進位 | 十六進位 |
| :--- | :---: | :---: |
| VGA 1 | `1` | `0x01` |
| DVI 1 | `3` | `0x03` |
| DVI 2 | `4` | `0x04` |
| DisplayPort 1 | `15` | `0x0F` |
| DisplayPort 2 | `16` | `0x10` |
| HDMI 1 | `17` | `0x11` |
| HDMI 2 | `18` | `0x12` |
| USB-C（常見值） | `27` | `0x1B` |

### `input-alt (VCP 0xF4)`（部分 LG 螢幕，macOS）

| 連接埠 | 十進位 | 十六進位 |
| :--- | :---: | :---: |
| HDMI 1 | `144` | `0x90` |
| HDMI 2 | `145` | `0x91` |
| DisplayPort 1 | `208` | `0xD0` |
| DisplayPort 2 | `209` | `0xD1` |
| USB-C／DisplayPort 3 | `210` | `0xD2` |

> **提示**：在 App 的 **「畫面切換 → 輸入控制方式」** 按 **「開始偵測」**，Windows 和 Linux 會自動讀取螢幕韌體回報的 `vcp(60(...))` 數值，不需要自己猜。

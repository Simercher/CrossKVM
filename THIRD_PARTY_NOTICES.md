# 第三方聲明

本文件說明 App 使用的第三方元件。授權條款以各元件隨附的英文原文為準。

## m1ddc

Apple Silicon 的 DDC 輔助程式建置自 [waydabber/m1ddc](https://github.com/waydabber/m1ddc)，採用 MIT 授權。原始碼、授權條款與確切版本放在 `resources/vendor/m1ddc/`，執行檔在本機編譯。Deskflow DDC 修改了上游的讀取轉換，改用 16 位元長度，並在顯示數值前驗證 Get VCP 回應的標頭、功能代碼、狀態與檢查碼；`headers/ddc_reply.h` 是本地新增的檔案。CrossKVM 另外移植了上游的一項修正，讓 Get VCP 要求的檢查碼包含來源位址。上游的 `LICENSE` 隨打包後的 App 一起放在輔助程式旁。

## Intel DDC 參考來源

Intel Mac 的輔助程式（`native/mac-intel-ddc.m` 與 `.h`）使用 IOKit／I2C，參考了 [MonitorControl 的 IntelDDC.swift](https://github.com/MonitorControl/MonitorControl/blob/7cfe64500d19cbbcbf82121a91c826f658a403bd/MonitorControl/Support/IntelDDC.swift)，採用 MIT 授權。感謝 MonitorControl、@JoniVR、@theOneyouseek、@waydabber 及其他貢獻者，原始的 IntelDDC 參考實作來自 @reitermarkus。其 MIT 聲明與參考版本放在 `resources/vendor/intel-ddc/`。不需要安裝 MonitorControl。

## Deskflow

內附的 [Deskflow](https://github.com/deskflow/deskflow) 1.27.0 是獨立的 `deskflow-core` 程序，沒有連結進 Rust 應用程式。Windows 使用未經修改的官方執行環境，並以固定的 SHA-256 摘要驗證。macOS 以固定版本的原始碼加上本地修補編譯，修補內容涵蓋主控端游標進入、接收端可見螢幕範圍與本機游標復原、游標擷取順序、不受 Caps Lock 影響的快捷鍵比對、選項未變動時的重新載入，以及傳輸診斷。修補標頭與建置腳本放在 `resources/deskflow/ddc-patches/`。實驗性的 Ubuntu 版本在目標 Ubuntu 基準上編譯未修改的固定版本原始碼。提交版本 `081f6478e654a112168879e67a41ce7d7e4ae3af` 的對應上游原始碼與授權條款，放在每個應用程式內的 `resources/deskflow/`。本專案與 Deskflow 維護者沒有隸屬關係。

Deskflow 採用 GPL-2.0-only WITH LicenseRef-OpenSSL-Exception 授權。其 Qt、OpenSSL、Microsoft 執行環境與其他相依元件保留各自的授權。Windows 保留完整的上游執行環境目錄，包括 DLL 與所附聲明。macOS 動態連結 Qt 6.8.3、靜態連結 OpenSSL 3.5.9；兩者確切的原始碼封存檔與授權條款隨引擎一起打包。私有引擎快取中的 Qt 函式庫可以替換。相關聲明見隨附的原始碼封存檔與 `resources/deskflow/licenses/`。本專案原創的 MIT 程式碼不會取代第三方授權。

## Ubuntu 執行環境

Ubuntu 使用系統的 `ddcutil`（GPL-2.0-or-later）以獨立程序送出 DDC/CI 指令；它由套件管理工具安裝，沒有嵌入 Rust 執行檔。X11 輸入橋接是使用系統 Xlib、RandR 與 XTest 函式庫的原創 MIT 程式碼。

Linux 引擎準備腳本以固定 SHA-256 的上游封存檔建置 libei 1.3.0 與 libportal 0.10.0，並打包它們的共享函式庫、對應原始碼封存檔與授權檔。Qt 6.8.3 採動態連結；對應的 qtbase 原始碼封存檔與授權條款隨執行環境一起提供。發行版提供的函式庫以 Debian 相依套件安裝。Linux 的 WebView 使用 WebKitGTK，配對憑證以 Secret Service 持久保存。

## Rust 與 Tauri 相依套件

Tauri 2 及其外掛、Tokio、serde、mdns-sd、keyring、rcgen 與密碼學相關 crate 保留各自的上游授權。確切版本記錄在 `src-tauri/Cargo.lock`。系統 WebView 在 macOS 為 WKWebView，在 Windows 為 Microsoft Edge WebView2。缺少 WebView2 的 Windows 電腦可能需要先安裝。

## JavaScript 相依套件

React、Vue、@tauri-apps/api、Vite、TypeScript、zod 與 Lucide 圖示套件保留各自的上游授權。確切版本記錄在 `pnpm-lock.yaml`。Tauri 應用程式附帶編譯後的前端資源並使用系統 WebView，不附帶 Electron／Chromium 執行環境。本專案原創的應用程式碼採用 MIT 授權，見 `LICENSE`。專案授權不會取代第三方授權。

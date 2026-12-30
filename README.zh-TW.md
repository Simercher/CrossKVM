<div align="center">
  <img src="resources/icons/app.png" width="88" alt="CrossKVM" />
  <h1>CrossKVM</h1>
  <p><strong>一台螢幕、兩台電腦、一套鍵盤滑鼠。</strong></p>
  <p><a href="README.md">English</a> · <strong>繁體中文</strong> · <a href="README.zh-CN.md">简体中文</a></p>
</div>

> **本專案 fork 自 [Fantasy1316/deskflow-ddc](https://github.com/Fantasy1316/deskflow-ddc)**（v0.5.0），為自用而修改。它不是原專案的官方版本，與 [Deskflow](https://github.com/deskflow/deskflow) 也沒有隸屬關係。App 畫面上的名稱目前仍是 **Deskflow DDC**。

把滑鼠游標推過螢幕邊緣，鍵盤、滑鼠和共用螢幕的訊號來源就一起切換到另一台電腦。鍵鼠共享使用內建的 Deskflow 1.27.0，螢幕切換使用 DDC/CI。

## 目前狀態

兩台電腦現在都使用本專案，不需要安裝原版 App，也不需要另外安裝 Deskflow。目前使用的組合是：

- **主控電腦（接鍵盤滑鼠）**：Apple Silicon Mac，使用本專案
- **另一台電腦**：Windows x64，使用本專案
- **共用螢幕**：Dell P2421

下列修改大多由主控電腦執行，所以只在 Mac 主控時實測過。邊界鎖定只能在主控電腦上開關。由 Windows 擔任主控電腦還沒有完整驗證，依網路分別配對仍在規劃中。

## 和原版的差異

- **邊緣停留時間**：游標要在邊緣停留 0.3 秒才切換。可以調整，設為 0 就立刻切換。
- **失敗與斷線處理**：切換無法確認（重試一次，約 8 秒）或兩台電腦斷線時，鍵鼠和螢幕都回到 Mac，並在選單列顯示提示。
- **緊急返回**：`Control + Option + Esc`。切換途中和邊界鎖定期間都有效，Caps Lock 開著也可以。
- **邊界鎖定**：`Control + Option + L`，或用主視窗、選單列的開關。鎖定後推到邊緣不會切換。
- **遊戲模式**：`Control + Option + G`。改傳滑鼠移動量，讓會鎖定滑鼠的遊戲能操作。僅限 Mac 主控。
- **邊緣行為可以選擇**：鍵鼠和螢幕一起切換，或只移交鍵鼠。
- **Dell 輸入源偵測**：修正 Dell P2421 讀取目前輸入源的問題。
- **三種介面語言**：繁體中文、簡體中文、English。
- **已移除**：App 內自動更新、原版安裝檔下載連結，以及直接切換的快捷鍵（`F10`）。

沿用原版的功能，例如檔案傳輸、剪貼簿檔案同步、Signal Switch 與 Ubuntu 支援，在本專案中沒有特別驗證過。

## 下載

目前還沒有正式發布的版本。`main` 分支每次 GitHub Actions 執行成功後，都會附上打包好的檔案，保留 7 天，需要登入 GitHub 才能下載。

| 平台                           | Workflow                                                                                        | 檔案          |
| ------------------------------ | ----------------------------------------------------------------------------------------------- | ------------- |
| macOS 14 以上（Apple Silicon） | [Tauri Build](https://github.com/Simercher/CrossKVM/actions/workflows/tauri.yml)                | `.app`（zip） |
| Windows x64                    | [Tauri Build](https://github.com/Simercher/CrossKVM/actions/workflows/tauri.yml)                | `.exe` 安裝檔 |
| Ubuntu x64 / arm64（實驗性質） | [Ubuntu experimental build](https://github.com/Simercher/CrossKVM/actions/workflows/ubuntu.yml) | `.deb`        |

- 不提供 Intel Mac 版本。
- 本專案的 App 名稱、識別碼和版本號（0.5.0）都和原版相同，所以會取代原版，不會並存。看得到 **邊界鎖定** 的就是本專案的版本。
- 使用 Windows 背景服務時，更新 Windows 版後要先停止共享，再按 **更新服務**。
- `.deb` 要選和你的 Ubuntu 版本（24.04 或 26.04）相同的那一個。
- Ubuntu 在 X11 工作階段可以當主控電腦，也可以被控制；在 Wayland 工作階段只能被控制，而 Ubuntu 26.04 的預設桌面只有 Wayland。第一次連線時，系統會要求允許遠端控制，必須按允許。Ubuntu 螢幕鎖定，或閒置太久而關閉時，會暫停共享；用接在 Ubuntu 上的鍵盤或滑鼠解鎖、喚醒後會自動恢復，無法從另一台電腦操作。如果不想常被暫停，請在 Ubuntu 把關閉螢幕的等待時間調長。Wayland 支援還沒有在實機上測試過。

## 建置（macOS）

需要 Xcode 命令列工具、CMake、Qt 6.8.3、Node.js 22、pnpm 11 與穩定版 Rust。

```bash
export PATH="$HOME/Qt/6.8.3/macos/bin:$PATH"
pnpm install --frozen-lockfile
pnpm prepare:engine
pnpm pack:mac
```

打包好的 App 在 `src-tauri/target/release/bundle/macos/`。複製到「應用程式」後，在系統設定允許「輔助使用」和「輸入監控」。這個版本沒有正式簽章，換上新版後可能要先移除舊的項目，再重新加入。

## 設定

1. 在螢幕的實體選單開啟 **DDC/CI**。
2. 兩台電腦都打開 **畫面切換**，掃描螢幕、選擇共用螢幕、按 **開始偵測**，填好輸入值並測試兩個方向。
3. 在 **裝置配對**，先讓接鍵盤滑鼠的電腦開始等待連線，再到另一台輸入 6 位數配對碼。

切換失敗時可以參考[螢幕相容性清單](docs/COMPATIBILITY.md)。

## 測試

```bash
pnpm test
pnpm typecheck
pnpm test:native
cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features --lib -- --test-threads=1
```

## 隱私

所有資料只在區域網路內傳輸。匯出的紀錄檔可能以明碼包含 6 位數配對碼，請不要公開分享。

## 授權

[MIT](LICENSE)，保留 Deskflow DDC contributors 的版權聲明。內建的 Deskflow 與其他第三方元件保留各自的授權，詳見[第三方聲明](THIRD_PARTY_NOTICES.md)。

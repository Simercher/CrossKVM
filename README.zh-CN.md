<div align="center">
  <img src="resources/icons/app.png" width="88" alt="CrossKVM" />
  <h1>CrossKVM</h1>
  <p><strong>一块显示器、两台电脑、一套键盘鼠标。</strong></p>
  <p><a href="README.md">English</a> · <a href="README.zh-TW.md">繁體中文</a> · <strong>简体中文</strong></p>
</div>

> **本项目 fork 自 [Fantasy1316/deskflow-ddc](https://github.com/Fantasy1316/deskflow-ddc)**（v0.5.0），为自用而修改。它不是原项目的官方版本，与 [Deskflow](https://github.com/deskflow/deskflow) 也没有隶属关系。应用界面上的名称目前仍是 **Deskflow DDC**。

把鼠标指针推过屏幕边缘，键盘、鼠标和共用显示器的输入源就一起切换到另一台电脑。键鼠共享使用内置的 Deskflow 1.27.0，显示器切换使用 DDC/CI。

## 当前状态

两台电脑现在都使用本项目，不需要安装原版应用，也不需要另外安装 Deskflow。目前使用的组合是：

- **主控电脑（连接键盘鼠标）**：Apple Silicon Mac，使用本项目
- **另一台电脑**：Windows x64，使用本项目
- **共用显示器**：Dell P2421

下列修改大多由主控电脑执行，所以只在 Mac 主控时实测过。边界锁定只能在主控电脑上开关。由 Windows 担任主控电脑还没有完整验证，按网络分别配对仍在规划中。

## 与原版的差异

- **边缘停留时间**：指针要在边缘停留 0.3 秒才切换。可以调整，设为 0 就立即切换。
- **失败与断线处理**：切换无法确认（重试一次，约 8 秒）或两台电脑断线时，键鼠和画面都回到 Mac，并在菜单栏显示提示。
- **紧急返回**：`Control + Option + Esc`。切换途中和边界锁定期间都有效，Caps Lock 开着也可以。
- **边界锁定**：`Control + Option + L`，或使用主窗口、菜单栏的开关。锁定后推到边缘不会切换。
- **游戏模式**：`Control + Option + G`。改为传送鼠标移动量，让会锁定鼠标的游戏能操作。仅限 Mac 主控。
- **边缘行为可以选择**：键鼠和画面一起切换，或只移交键鼠。
- **Dell 输入源检测**：修正 Dell P2421 读取当前输入源的问题。
- **三种界面语言**：简体中文、繁体中文、English。
- **已移除**：应用内自动更新、原版安装包下载链接，以及直接切换的快捷键（`F10`）。

沿用原版的功能，例如文件传输、剪贴板文件同步、Signal Switch 与 Ubuntu 支持，在本项目中没有专门验证过。

## 下载

目前还没有正式发布的版本。`main` 分支每次 GitHub Actions 运行成功后，都会附上打包好的文件，保留 7 天，需要登录 GitHub 才能下载。

| 平台                             | Workflow                                                                                        | 文件          |
| -------------------------------- | ----------------------------------------------------------------------------------------------- | ------------- |
| macOS 14 及以上（Apple Silicon） | [Tauri Build](https://github.com/Simercher/CrossKVM/actions/workflows/tauri.yml)                | `.app`（zip） |
| Windows x64                      | [Tauri Build](https://github.com/Simercher/CrossKVM/actions/workflows/tauri.yml)                | `.exe` 安装包 |
| Ubuntu x64 / arm64（实验性质）   | [Ubuntu experimental build](https://github.com/Simercher/CrossKVM/actions/workflows/ubuntu.yml) | `.deb`        |

- 不提供 Intel Mac 版本。
- 本项目的应用名称、标识符和版本号（0.5.0）都与原版相同，所以会取代原版，不会并存。能看到 **边界锁定** 的就是本项目的版本。
- 使用 Windows 后台服务时，更新 Windows 版后要先停止共享，再点击 **更新服务**。
- `.deb` 要选择与你的 Ubuntu 版本（24.04 或 26.04）相同的那一个。
- Ubuntu 在 X11 会话中可以当主控电脑，也可以被控制；在 Wayland 会话中只能被控制，而 Ubuntu 26.04 的默认桌面只有 Wayland。首次连接时，系统会要求允许远程控制，必须选择允许。Ubuntu 屏幕锁定，或闲置太久而关闭时，会暂停共享；用接在 Ubuntu 上的键盘或鼠标解锁、唤醒后会自动恢复，无法从另一台电脑操作。如果不想经常被暂停，请在 Ubuntu 中把关闭屏幕的等待时间调长。Wayland 支持还没有在实机上测试过。

## 构建（macOS）

需要 Xcode 命令行工具、CMake、Qt 6.8.3、Node.js 22、pnpm 11 和稳定版 Rust。

```bash
export PATH="$HOME/Qt/6.8.3/macos/bin:$PATH"
pnpm install --frozen-lockfile
pnpm prepare:engine
pnpm pack:mac
```

打包好的应用在 `src-tauri/target/release/bundle/macos/`。复制到“应用程序”后，在系统设置中允许“辅助功能”和“输入监控”。此版本没有正式签名，换上新版后可能要先移除旧的条目，再重新添加。

## 设置

1. 在显示器的实体菜单中开启 **DDC/CI**。
2. 两台电脑都打开 **显示器切屏**，扫描显示器、选择共用显示器、点击 **开始检测**，填好输入值并测试两个方向。
3. 在 **设备配对**，先让连接键盘鼠标的电脑开始等待连接，再到另一台输入 6 位配对码。

切换失败时可以参考[显示器兼容性清单](docs/COMPATIBILITY.md)（繁体中文）。

## 测试

```bash
pnpm test
pnpm typecheck
pnpm test:native
cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features --lib -- --test-threads=1
```

## 隐私

所有数据只在局域网内传输。导出的日志可能以明文包含 6 位配对码，请不要公开分享。

## 许可证

[MIT](LICENSE)，保留 Deskflow DDC contributors 的版权声明。内置的 Deskflow 与其他第三方组件保留各自的许可证，详见[第三方声明](THIRD_PARTY_NOTICES.md)（繁体中文）。

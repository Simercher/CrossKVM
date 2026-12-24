<div align="center">
  <img src="resources/icons/app.png" width="88" alt="CrossKVM" />
  <h1>CrossKVM</h1>
  <p><strong>One monitor. Two computers. One keyboard and mouse.</strong></p>
  <p><strong>English</strong> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.zh-CN.md">简体中文</a></p>
</div>

> **This is a fork of [Fantasy1316/deskflow-ddc](https://github.com/Fantasy1316/deskflow-ddc)** (v0.5.0), modified for personal use. It is not an official release of that project, and it is not affiliated with [Deskflow](https://github.com/deskflow/deskflow). The app itself is still named **Deskflow DDC**.

Move the pointer across the screen edge and your keyboard, mouse and the shared monitor's input switch to the other computer together. Input sharing is done by the bundled Deskflow 1.27.0, and monitor switching by DDC/CI.

## Status

Only the macOS side has been changed so far. The tested setup is:

- **Controller (keyboard and mouse plugged in):** Apple Silicon Mac running this fork
- **Other computer:** Windows running the original [deskflow-ddc v0.5.0](https://github.com/Fantasy1316/deskflow-ddc/releases)
- **Shared monitor:** Dell P2421

The Windows app therefore has none of the changes below. A Windows build of this fork, per-network pairing and a Windows controller are planned.

## What this fork changes

- **Edge dwell:** the pointer must rest at the edge for 0.3 s before switching. Adjustable; 0 switches at once.
- **Failure and disconnect handling:** if a switch cannot be confirmed (one retry, about 8 s), or the computers disconnect, keyboard, mouse and monitor return to the Mac and a notice appears in the menu bar.
- **Emergency return:** `Control + Option + Esc`. It works during a switch and while the edge is locked, even with Caps Lock on.
- **Edge Lock:** `Control + Option + L`, or the switch in the window or menu bar. Blocks edge crossing.
- **Game Mode:** `Control + Option + G`. Sends relative mouse motion so games that capture the mouse work. Mac controller only.
- **Choice of edge behaviour:** switch keyboard, mouse and monitor together, or hand over only keyboard and mouse.
- **Dell input detection:** fixes reading the current input source on the Dell P2421.
- **Three interface languages:** English, Traditional Chinese and Simplified Chinese.
- **Removed:** the in-app updater, links to upstream installers, and the direct switch hotkey (`F10`).

Features inherited from upstream, such as file transfer, clipboard file sync, Signal Switch, Intel Mac and Ubuntu support, have not been specifically verified in this fork.

## Build (macOS)

Requirements: Xcode command line tools, CMake, Qt 6.8.3, Node.js 22, pnpm 11 and stable Rust.

```bash
export PATH="$HOME/Qt/6.8.3/macos/bin:$PATH"
pnpm install --frozen-lockfile
pnpm prepare:engine
pnpm pack:mac
```

The app is written to `src-tauri/target/release/bundle/macos/`. Copy it to `/Applications`, then allow it under **Accessibility** and **Input Monitoring**. The build is not properly signed, so after replacing it you may need to remove the old entry there and add the app again.

## Setup

1. Turn on **DDC/CI** in the monitor's on-screen menu.
2. On both computers, open **Display Switching**, scan displays, pick the shared monitor, run **Detect Protocol**, set the input values and test both directions.
3. In **Pairing**, start waiting on the computer with the keyboard and mouse, then enter the 6-digit code on the other one.

See [monitor compatibility](docs/COMPATIBILITY.md) (Traditional Chinese) if switching fails.

## Tests

```bash
pnpm test
pnpm typecheck
pnpm test:native
cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features --lib -- --test-threads=1
```

## Privacy

All traffic stays on your local network. Exported logs may contain the 6-digit pairing code in plain text, so do not share them publicly.

## License

[MIT](LICENSE), keeping the copyright notice of the Deskflow DDC contributors. Bundled Deskflow and other third-party components keep their own licenses; see [third-party notices](THIRD_PARTY_NOTICES.md) (Traditional Chinese).

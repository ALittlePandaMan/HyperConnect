# 开发指南

## 项目结构

| 位置 | 职责 |
| --- | --- |
| [hc-app](../crates/hc-app/src/main.rs) | GPUI 桌面界面、系统托盘和投屏窗口 |
| [hc-runtime](../crates/hc-runtime/src/lib.rs) | 会话生命周期、互联功能调度和 GitHub 更新检查 |
| [hc-account](../crates/hc-account/src/lib.rs) | 小米账号交互式登录和云服务 |
| [hc-mirror](../crates/hc-mirror/src/lib.rs) | 投屏画面、坐标映射和 Windows 媒体解码 |
| [hc-audio-receiver](../crates/hc-audio-receiver/README.md) | 妙播发现、控制与播放 |
| [vendor](../vendor/README.md) | 局域网会话和协议定义及原作者声明 |

## 在 Windows 上验证

使用 Windows x64、稳定版 Rust MSVC 工具链和 PowerShell 7，安装 Visual Studio 的 C++ 桌面开发工作负载与 Windows SDK。项目以根目录 `Cargo.lock` 为准，两个独立的局域网库各自保留锁文件。

在仓库根目录运行 `./scripts/Verify-Windows.ps1` 可按 CI 顺序检查接收器许可、运行工作区及局域网库测试，并构建 `target/release/hc-app.exe`。只做开发调试时可用以下命令。

```powershell
cargo test --locked --workspace --release
cargo run --locked --release -p hc-app
```

标记为 `ignored` 的用例可能访问真实账号、设备、剪贴板或音频端点。先阅读对应说明，再按需单独执行。请避免在公用电脑上使用真实账号做测试。

## 手动验收

- 电脑网线、手机 Wi-Fi 接入同一局域网，同账号登录，检查「融合设备中心」和「小米妙播」能否发现电脑。
- 先打开有声视频再投屏，确认电脑出声，关窗后回到手机。暂停视频、先投屏再播放，重复一次。
- 先从妙播选择电脑，拖动手机端音量，再开关投屏。检查有无双声，关窗后电脑应继续播放。
- 从托盘正常退出，重新启动客户端，解锁手机后检查能否重新发现电脑。
- 用无敏感信息的临时文件和测试笔记验证互传、图片粘贴和跨端同步。

## 版本与发布

日常推送和 Pull Request 仅触发 [Windows CI](../.github/workflows/ci.yml)。[Windows release](../.github/workflows/release.yml) 只接受在主仓库 `main` 上手动发起的任务。

1. 更新根目录 `Cargo.toml` 的 `[workspace.package].version`，例如 `0.2.0`。执行 `cargo check -p hc-app` 刷新锁文件，再运行 `./scripts/Check-Version.ps1 -Version 0.2.0`。检查并提交清单和锁文件。
2. 在 Actions 中选择 Windows release，指定 `main`，填写相同版本号。保持 `publish` 未选中可测试打包，不创建标签或 Release。
3. 发布前核对代码、素材授权和依赖许可声明。只有明确勾选 `publish` 并且检查通过，工作流才会创建对应提交的 `vX.Y.Z` 标签及正式 Release，上传 Windows x64 便携 ZIP 和 SHA-256 文件。已有标签不会覆盖。

[更新检查](../crates/hc-runtime/src/updates.rs)仅在点击「检查更新」时访问固定的 GitHub 仓库。客户端比较稳定版语义版本号，确认后在浏览器打开指定版本的发布页，不会自动运行下载的文件。

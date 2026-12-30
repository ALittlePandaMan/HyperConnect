<h1 align="center">小米设备互联 · HyperConnect</h1>

<p align="center">在 Windows 上操控小米手机、接收手机声音，在两台设备间互传文件和复制粘贴。</p>

<p align="center"><strong>简体中文</strong> · <a href="README.en.md" lang="en">English</a></p>

<p align="center">
  <a href="https://github.com/ALittlePandaMan/HyperConnect/actions/workflows/ci.yml"><img alt="Windows 构建" src="https://github.com/ALittlePandaMan/HyperConnect/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="代码许可 MIT" src="https://img.shields.io/badge/code-MIT-0e7490"></a>
  <img alt="Windows x64" src="https://img.shields.io/badge/Windows-x64-2563eb">
</p>

<p align="center">
  <a href="#从源码运行"><strong>从源码运行</strong></a> ·
  <a href="#连接手机"><strong>连接手机</strong></a> ·
  <a href="docs/DEVELOPMENT.md">开发指南</a> ·
  <a href="https://github.com/ALittlePandaMan/HyperConnect/issues">问题反馈</a>
</p>

HyperConnect 是面向小米手机用户的第三方 Windows 桌面客户端，使用 Rust 和 GPUI 开发。手机和电脑登录同一小米账号后，可以从电脑打开妙享桌面，也可以在支持的手机上从「融合设备中心」向电脑发起投屏。妙播接收器内置于主程序，无需另外启动接收器或安装小米电脑管家。

**当前提供源码，尚未发布正式安装包。** 已在 Windows x64 和小米 14 上验证主要互联流程。其他手机、平板及不同 HyperOS 版本的可用功能取决于系统支持、账号权限和网络环境。

## 核心功能

| 功能 | 使用方式 |
| --- | --- |
| 妙享桌面 | 查看和操控手机画面，打开最近应用，将投屏窗口置顶或全屏显示。 |
| 小米妙播 | 在手机上选择电脑播放声音并调节音量。关闭投屏时，已手动开启的妙播会继续播放。 |
| 小米互传 | 拖入文件发送，接收完成后从通知打开文件或查看存储位置。 |
| 跨端剪贴板 | 在设置中开启剪贴板同步，在已连接设备间复制粘贴。 |
| 云相册 | 浏览照片、视频、相册和最近删除，查看文件详情与传输进度。 |
| 云笔记 | 编辑带格式的笔记，插入或粘贴图片，按 Ctrl+S 保存。 |
| 查找设备 | 查看账号下的设备及可用的位置信息。 |

## 从源码运行

准备 Windows 10 或 11 x64、[Rust 稳定版 MSVC 工具链](https://rustup.rs/) 和 [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)。安装「使用 C++ 的桌面开发」及 Windows SDK。首次构建需要联网下载依赖。

```powershell
git clone https://github.com/ALittlePandaMan/HyperConnect.git
cd HyperConnect
cargo build --locked --release -p hc-app
.\target\release\hc-app.exe
```

## 连接手机

1. 让手机和电脑接入同一局域网。电脑可用网线，手机连接同一路由器的 Wi-Fi。访客网络或设备隔离可能阻止发现。
2. 在手机上开启小米互联相关功能，点亮并解锁手机。打开电脑端「登录小米账号」，扫码确认登录。
3. 在电脑端「设备互联」看到「局域网连接」后，点击「妙享桌面」。也可以在手机「融合设备中心」选择电脑发起投屏。
4. 只想听声音时，先播放一段手机控制中心能识别的有声媒体，在「小米妙播」里选择 Windows 计算机名。某些应用或受保护内容可能无法流转。

关窗后如需停止后台连接，请从托盘选择「退出 HyperConnect-RS」。可在「设置 → 通用」管理开机自启动和检查更新。检查更新只访问 GitHub，发现新版本后由你确认是否打开下载页。

## 常见问题

- **找不到电脑**　先确认账号一致、手机已解锁，电脑端显示局域网连接。检查 Windows 防火墙是否允许应用在当前可信网络通信。如有多个接收端同时运行，先从托盘退出其他客户端再试。
- **关闭投屏后电脑仍有声音**　如果投屏前已选中电脑妙播，关窗会保留原播放设备。要改回手机，请在妙播面板切回本机。
- **数据存在哪里**　客户端的本地数据位于 `%LOCALAPPDATA%\HyperConnect-RS`。云服务操作会影响当前账号的数据，排查时请勿上传登录二维码、凭据、本地数据库或含个人信息的完整日志。

## 参与开发

[构建、测试与版本管理](docs/DEVELOPMENT.md) · [妙播接收器](crates/hc-audio-receiver/README.md) · [第三方声明](THIRD_PARTY_NOTICES.md)

提交问题时，请注明 Windows 版本、设备型号、HyperOS 版本、连接方式和复现步骤。欢迎提交兼容性反馈及 Pull Request。

## 许可与致谢

项目自有代码采用 [MIT 许可证](LICENSE)。感谢 [mi-hyperconnect-lite](https://github.com/Aurum807/mi-hyperconnect-lite)、[HyperClix](https://github.com/ZeroFormStudio/HyperClix)、[MiAirPlay](https://github.com/Luqijian/miair-play) 等开源项目。

本项目由社区独立开发，与小米公司无隶属关系。小米客户端图标、设备图片、商标及其他第三方素材的权利归相应权利人所有，未纳入本项目的 MIT 授权。详见[第三方声明](THIRD_PARTY_NOTICES.md)。

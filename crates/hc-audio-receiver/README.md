# HyperConnect 妙播接收器

Windows x64 客户端已将这个 Rust 库编入 `hc-app.exe`。启动主程序并登录后，[局域网会话](../hc-runtime/src/native/miplay.rs)负责验证同账号手机、选择网卡和启动接收器。妙播和投屏使用同一个 Windows 应用音频会话，无需单独启动程序或安装小米电脑管家。

## 投屏与独立播放

- 在手机「小米妙播」选择电脑时，接收器将音频送到 Windows 默认输出设备。手机端的音量指令只修改本应用的会话音量。
- 打开妙享桌面后，优先播放投屏自带音轨。已有手动妙播时，保留这一路声音。关闭投屏后，手动播放继续。
- 出现画面 3 秒后，如果最近没有收到有效的投屏声音，客户端会尝试请求手机开启妙播。在手机尚未注册回调时，最多再等 12 秒。最后一个投屏窗口关闭时，只释放因投屏而请求的播放。连接归属和取消逻辑见 [projection.rs](src/projection.rs)。

## 接入与生命周期

1. 宿主完成账号和设备校验后创建 `Endpoint`，传入当前电脑和手机的 IPv4、所选物理网卡的 MAC、持久化标识、三字节短标识和 Windows 电脑名。IP 地址只用于限制网络范围。
2. 调用 `service::start(endpoint, on_event)` 并持有 `Service`。监听仅限当前网卡和已验证手机。发现使用 UDP 5353，控制连接优先使用 TCP 8899。端口冲突时尝试临时端口，空闲时检查原端口是否恢复。工作线程通过回调发送事件，回调应避免阻塞。
3. 控制连接完成双向认证后才允许查询、播放和调音。兼容 `mirrorMode=1` 和 `mirrorMode=2`。回连目标限定为当前手机的非特权端口。
4. `Submitted` 表示 PCM 已提交给 Windows，`Signal` 表示检测到非静音样本。两者都不能单独证明扬声器实际出声。关闭辅助控制连接不应中断另一连接上的媒体流。
5. 使用 `refresh_discovery()` 刷新发现记录。切换手机、网卡或账号前，在阻塞工作线程调用 `shutdown()` 或释放句柄，等待撤销广播并回收工作线程。

## 验证

在项目根目录运行。以下命令使用 PowerShell 7 和 Windows x64 Rust MSVC 工具链，需要本机已缓存锁定的依赖。

```powershell
cargo test --release --offline --locked -p hc-audio-receiver --all-targets -- --include-ignored --skip observe_phone_queries --test-threads=1
cargo clippy --release --offline --locked -p hc-audio-receiver --all-targets -- -D warnings
./crates/hc-audio-receiver/scripts/Check-MIT.ps1
```

部分测试需要可用的 Windows 音频输出设备。共享输出测试提交静音，音量测试调整并恢复测试进程的会话音量。上述命令跳过需要真实手机发送查询的被动监听测试。

小米 14 与有线连接的 Windows x64 电脑在同一局域网实测通过了以下场景。

| 初始状态 | 操作 | 观察结果 |
| --- | --- | --- |
| 手机正在播放 | 打开、关闭妙享桌面 | 电脑自动出声，关窗后声音回手机 |
| 已手动妙播到电脑 | 手机调音，再打开、关闭妙享桌面 | 调音有效，投屏无双声，关闭后电脑继续播放 |
| 视频暂停 | 先打开妙享桌面，再播放视频、关窗 | 电脑出声，关窗后声音回手机 |

第一和第三项均观察到投屏自带音轨。无音轨时请求妙播的控制逻辑已做本地测试，仍需在实际不提供投屏音频的设备上验证。其他型号、电脑使用 Wi-Fi 时的行为也需独立确认。

## 代码来源和依赖

- 初始认证和双向认证使用 MIT 许可的 [MiAirPlay 模块](vendor/mi-channel/ORIGIN.md)，保留了[原作者声明](vendor/mi-channel/LICENSE)。控制流程和连接管理由本库实现。
- 接收器的 Windows x64 编译和运行依赖使用 MIT 许可或双许可中的 MIT 选项，详见[第三方声明](THIRD_PARTY_NOTICES.md)。依赖版本见[工作区锁文件](../../Cargo.lock)。修改依赖后，先审查差异，再运行 `./crates/hc-audio-receiver/scripts/Check-MIT.ps1 -UpdateNotices`，随后重新检查。
- 设备发现、控制、WFD 和媒体拆包使用 Rust 实现。Windows 音频后端复用了 HyperConnect [hc-mirror](../hc-mirror/src/decoder/audio.rs) 的解码、播放和媒体缓冲管理逻辑，增加了应用会话音量和媒体管线。
- 发现和传输参考 [RFC 6762](https://www.rfc-editor.org/rfc/rfc6762)、[RFC 6763](https://www.rfc-editor.org/rfc/rfc6763)、[RFC 2250](https://www.rfc-editor.org/rfc/rfc2250) 与 [RFC 3551](https://www.rfc-editor.org/rfc/rfc3551)。Windows 后端使用 [AAC 解码器](https://learn.microsoft.com/en-us/windows/win32/medfound/aac-decoder) 和[音频会话音量](https://learn.microsoft.com/en-us/windows/win32/coreaudio/volume-controls)。
- 互操作字段来自现有本机测试记录，并对照了 Apache-2.0 项目 Songloft 的[使用说明](https://github.com/songloft-org/songloft-plugin-miot/blob/9bffdb65f9b572cfaa1985beeb11a64947bdb539/docs/miplay.md)、[协议测试](https://github.com/songloft-org/songloft-plugin-miot/blob/9bffdb65f9b572cfaa1985beeb11a64947bdb539/tests/miplay_protocol.test.mjs)、[测试工具](https://github.com/songloft-org/songloft-plugin-miot/blob/9bffdb65f9b572cfaa1985beeb11a64947bdb539/tests/miplay_helpers.mjs)及[控制消息定义](https://github.com/songloft-org/songloft-plugin-miot/blob/9bffdb65f9b572cfaa1985beeb11a64947bdb539/src/receiver/miplay/control.ts)。该项目仅用于对照互操作行为，没有引入其源码或依赖。
- 本目录使用 [MIT 许可证](LICENSE)。上述检查只覆盖接收器，整个桌面应用的其他依赖和素材见[项目第三方声明](../../THIRD_PARTY_NOTICES.md)。

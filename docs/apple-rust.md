# AM Light · Apple Rust 开发分支

这个分支面向 Windows x64 上使用 Apple Music 原生后端的听众。基线为 [上游 main 的 0d38f49](https://github.com/N20xDuli/AM-Light/commit/0d38f4959a0884f46084da38a978c0372251bc21)。上游的 Cargo 包版本仍沿用旧版本号。查看实际构建请用「关于」里的 Apple Rust 和提交号。

## 使用

1. 保留 Microsoft Store 版 Apple Music 及其后台播放服务。完成本人授权后，在 AM Light 里选择「Apple Music 原生」。平时可以只用 AM Light 界面。不需要另外运行 AMExclusive。切换版本前，请退出其他 AM Light 实例。
2. 首次试独占前，先调低 DAC 或耳放的硬件音量。独占时软件音量和系统静音可能无效。WASAPI 使用 Windows 默认输出设备。要切换，先关闭独占并等待设备释放，在设置中搜索「独占输出设备」，选择 WASAPI 或已安装的 x64 ASIO 驱动，再开启独占。ASIO 使用前两个输出通道。
3. 保持「允许重采样」关闭可避免程序为适配设备而改采样率。设备不支持源格式时看实际报错。驱动失效不会被解释成用户改选了 WASAPI。若提示设备释放失败，请先退出播放程序并重启播放服务，确认设备已释放后再试。
4. 音质信息分开显示解码和输出。资料库的可用规格、音质偏好或格式范围无法证明本次播放的采样率。没有当前曲目的有效报告时，界面不会用最高档规格填空。相同的采样率和位深也无法证明 PCM 逐样本相同。
5. 本分支沿用正常用户配置和插件目录。首次试用前可以备份设置。带 `apple-rust` 构建标记的版本跳过上游自动更新和启动时的静默安装，手动检查仍指向上游。安装上游包会切回上游功能。

## 歌词与主页

- 使用 Apple Music 原生或网页后端时，搜索默认只查询 Apple Music。点搜索框右侧的「切换」可以加入网易云结果。选择会保存，各来源的缓存相互隔离。这个选项不改变歌词来源。
- 原生后端单独保存歌词来源。默认使用 Apple Music，按可信的当前曲目 ID 请求。手动为本曲导入的歌词优先。无匹配时可手动改用其他来源。部分歌曲只提供逐行时间或无歌词。
- [Folia 0.5.3 源码与安装说明](https://github.com/dahaox3/AM-Light/tree/91f8ceaec493a293640a6a8fbed71dbd31ac66b0)位于独立的 [feature/folia-lyrics 分支](https://github.com/dahaox3/AM-Light/tree/feature/folia-lyrics)，运行需要 WebView2 Runtime。插件保留自身的 AGPL-3.0 许可和第三方声明。未安装插件时仍可使用标准歌词页。
- 从插件分支运行 `npm run build` 会自动校验并准备 [lantudou 的 full6 和 own2 手写模型](https://github.com/dahaox3/AM-Light/tree/91f8ceaec493a293640a6a8fbed71dbd31ac66b0/models/bihua)。两份原始权重单独适用 CC BY-NC-ND 4.0，仅限非商业用途。需要时在「流光」设置中打开「逐笔手写」。
- 普通歌词页沿用主页播放条，点击歌词按钮或小封面可收起页面。在右上角通过当前样式名称切换样式和背景。纯净全屏会隐藏工具栏、播放条和插件控件，可用 Esc、F11 或双击退出。
- 合入 ShiomiMio 的 [emoji 修复](https://github.com/N20xDuli/AM-Light/pull/24) 和 [日语注音](https://github.com/N20xDuli/AM-Light/pull/25)。标准歌词页的日语读音依赖 Windows 日语基本输入功能，默认关闭。
- 首页「为你精选」按实际显示尺寸选择较高分辨率封面，适配高 DPI 与分页。原图尺寸受 Apple 提供的资源限制。

## ASIO 与歌词时间

AM-Light 用当前曲目、最近一次跳转、解码起点和 ASIO 已提交的有效音频帧校准播放位置。暂停时释放独占设备，恢复后重新核对连续性。等待音频数据时输出的静音不计入歌曲进度。无缝播放时用曲目交界帧定位下一首。设备延迟只扣一次。

Folia 使用原版外部时钟和歌词行选择逻辑。播放器不会自动改写全局或单曲偏移。快速拖动或切歌后，收到可靠的音频位置之前可能短暂使用临时进度。校时无法修正歌词文件本身的时间戳，也无法测量耳机或扬声器的实际发声时间。

## 构建与测试

使用 Windows x64、Rust MSVC 工具链、Visual C++ x64 生成工具和 Windows SDK。在仓库根目录的 x64 开发者 PowerShell 中执行下列命令。

```powershell
$env:AM_LIGHT_BUILD_CHANNEL = "apple-rust"
$env:AM_LIGHT_BUILD_TIME = (git rev-parse --short=9 HEAD).Trim()
cargo build --locked --release --target x86_64-pc-windows-msvc --bin AM-Light
```

将输出的 `AM-Light.exe` 与仓库内的 `c_proxy/amp_proxy.dll` 放在同一目录。分发时随附 `LICENSE`、`THIRD_PARTY_NOTICES.md` 和 `c_proxy/am_exclusive/rust_audio/NOTICE`（命名为 `NOTICE-ASIO.txt`）。同时保留 `assets/fonts/OFL.txt` 及 `c_proxy/am_exclusive/third_party/` 内 MinHook 和 SPSCQueue 的完整许可证。构建脚本从源码编译并嵌入当前音频组件。不要手工复制旧的 `am_exclusive_hook.dll`。

宿主和 ASIO 输出由 Rust 实现。WASAPI 与现有 Windows 音频接口保留 C++ 实现。驱动由设备厂商提供。离线测试说明见 [Rust ASIO 测试文档](../c_proxy/am_exclusive/rust_audio/README.md)。以下命令只选取合成数据测试，不要求播放歌曲。

```powershell
$env:AM_LIGHT_TEST_SANDBOX = "1"
cargo test --locked --lib -- --test-threads=1 am_exclusive:: exclusive_endpoint_ webview_overlay_ inspector_quality_ apple_lyrics_ lyric_cursor_ am_agent::manual_seek:: am_agent::gapless::resume:: apple_search_ bridge_ws_folia_
.\c_proxy\am_exclusive\rust_audio\tests\run_offline.ps1 -Repeat 15
```

模拟测试可验证样本转换、队列完整性、事件顺序和失败处理。真实 DAC 的时钟、驱动行为、听感及端到端歌词延迟仍需在具体设备上验证。

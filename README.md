# Folia · 流光 / AM-Light 本地歌词插件

插件版本 0.5.3，基于 Folia 0.8.6，适配 AM-Light 官方主线 0d38f49 及 dahaox3/AM-Light 的 feature/apple-rust-player 分支。此版本独立维护。界面中所有“无声预览”都只用自制测试词、图形和模拟时间，不包含音频。插件不向播放器发送播放、切歌、暂停或跳转命令。宿主继续负责音频输出。

## 使用

本分支包含独立歌词插件源码和 [lantudou 的两份手写模型](models/bihua/README.md)。模型单独适用 [CC BY-NC-ND 4.0](https://creativecommons.org/licenses/by-nc-nd/4.0/)，仅限非商业使用。播放器请使用 [Apple Rust 分支](https://github.com/dahaox3/AM-Light/tree/feature/apple-rust-player)。

在 Windows 上安装 WebView2 Runtime，按下方[构建与测试](#构建与测试)中的前两条命令生成 `dist2`。退出播放器，把 `dist2` 内的文件和子目录复制到 `%APPDATA%\AMLight\plugins\local.folia-luminous`，确保 `plugin.json` 直接位于这个目录下。重开播放器，在歌词插件列表中选择「Folia · 流光」。

在普通歌词页中移动指针，点右上角的当前样式名称。首次打开默认选择「流光」，可在 20 种样式间切换。每种样式沿用 Folia 的动效和间奏，画质设置独立调节。面板标明词源和时间精度。只有逐行时间时，逐字动画使用估算值。拖动到一句中间时，首个词按当前进度初始化。纯净全屏隐藏操作按钮和播放栏，按 Esc、F11 或双击歌词退出。打开设置前先退出全屏。

「逐笔手写」默认关闭。打开后，支持的汉字和假名按笔顺写入，英文仍按原样式发光。「字体与配色」可切换已安装的楷体、宋体等。主机单独记住流光的逐笔开关，关闭后取消未完成的模型读取，停止对应推理线程。米偌等自身依赖笔画的独立样式有自己的逻辑。

新版宿主把校准后的播放位置、帧率设置和全屏状态送给插件。帧调度兼容时间戳被取整到毫秒的情况。帧率上限跟随 AM-Light，显示器、WebView2 呈现和显卡负载可能使实际速率低于设置。「画质与帧率」里的「流光背景精度」只调整隐现背景分辨率，不会缩放歌词文字层。以 16∶9 屏幕为例，自适应档的流体层上限为 1920×1080，像素层上限为 2560×1440。连续掉帧时会降至节能档。节能档每层最高 1280×720，原生档每层最高 3840×2160。

与支持 AMT1 的宿主配合时，插件能识别二进制进度的采样时间，播放中补偿传输耗时，过滤迟到的旧包。暂停使用已冻结时间。时间戳在支持该扩展的 Folia 通道内传递，旧宿主仍能使用基础时间信号。新宿主会在确认跳转后更新跳转序号，插件收到时会刷新当前字的初始状态。正常换行仍按原时序进场。落在封面或字体上的 28 个大型资源按需读取，离线单文件预览自行内嵌资源。

「云阶」「流光」「心象」去除了整行与单词进场时的模糊，保留渐显、放大回落、外层光晕和退场虚化。「回环」首次显示时前方歌词清晰，后方仍有景深。「莫奈」切换主唱行时立即对焦，待唱和已唱的歌词仍会虚化。

「提前 10」会把歌词时间向前调 10 毫秒，适合歌词落后于人声的情况。「推迟 10」相反。初始值为零。原生音频链路需要另行实听或测量。新版宿主会在下次打开时恢复支持的显示偏好，包括样式、背景图层、颜色来源和动态开关。旧宿主使用临时网页地址，重开时可能无法恢复偏好。

### 背景与过渡

「隐现」沿用 Folia 的像素和流体两层。选「封面与主题」会把主题底色和高亮色加入背景，选「仅封面取色」会让两层从当前封面取色。纯色封面变化较小，缺少封面时暂用主题色。「可读性叠色」独立调节最上面的主题底色，调至 100% 会盖住下方图层。

「混合」下，像素颜色和底色太接近时，插件会用同色系的亮色或暗色保留点阵纹理。流体配色、像素透明度和单图层设置保持原值。页面重新可见时，静止的背景在暂停位置补画一次。支持预热的宿主初次打开「流光」或「云阶」时可复用后台已初始化的隐现背景。切歌会清除上一首歌词。

「仅播放时动态」开启时暂停即冻结隐现背景，关闭后暂停时仍缓慢流动。「增强节拍响应」依赖实时频谱。基础速度与音频响应最大速度相同时，该层速度不随声音变化。「静态效果」优先于背景动态和柔和过渡。部分歌词样式自带背景，切回支持共享背景的样式后会沿用之前的设置。莫奈与漫游的图片来源使用歌曲封面，未接入 Folia 的自定义图片库。

## 构建与测试

使用 Node.js 24、npm 11、64 位 Windows 和 Edge 或 Chrome。浏览器也可用 CHROME_PATH 指定。压缩包包含渲染器实际依赖的上游文件和扫描样式所用目录，来自 Folia 版本 770fe5c925249bd1ae43b91cf067cfd819c777ed。上游文件保留原貌。入口在 v2/entry.tsx，适配差异集中在 v2/build.mjs、host.tsx、adapter.mjs、ink.ts、controls.tsx。v2/bridge-main.js 是本地测试桥的副本。正式运行时由 AM-Light 注入网页桥接脚本。

    npm ci --ignore-scripts --legacy-peer-deps --no-audit --no-fund
    npm run build
    npm test
    npm run demo
    npm run panels
    npm run quality
    npm run motion
    node v2/sharp-motion-test.mjs
    node v2/partita-motion-test.mjs
    node v2/partita-motion-test.mjs --dot

后两项按 225% 缩放检查云阶的汉字和圆点，在字形放大与回落期间分别记录字面边缘宽度与光晕强度。截图和数据写入 `checks/v2/partita-sharp`。要对照旧版，可将 `PLUGIN_DIR` 设为 0.5.1 的公开插件目录，给后两项命令加上 `--measure`。记录基线后清除该环境变量，再用 `--compare` 代替 `--measure` 复测成品。

运行 `node v2/foreground-motion-test.mjs` 可检查「心象」「回环」「莫奈」在 225% 缩放下的主唱字、景深与退场效果。给命令附加 0.5.2 公开插件目录的路径，可用相同的合成词和时间轴对照上一版。截图和数据写入 `checks/v2/foreground-053`。

`npm run panels` 会依次检查 20 种样式和 5 类背景。如果选择了不带模型的插件压缩包，测试会单独记录米偌缺少的模型文件，其余资源错误仍会导致失败。

npm run motion 用独立无声 WebView 测试页验证中英文词状态、暂停、进度前后跳和乱序包。需要已安装 Edge，也可用 EDGE_PATH 指定可执行文件。若要复现完整页面冷启动对照，请自行将旧版 0.3.1 的公开构建放入 checks/v2/archive-031/dist2 后运行 node v2/startup-test.mjs。测试只用合成输入，不包含用户歌曲和旧版模型。

`export` 下的单文件预览可离线打开。测试命令须在源码根目录运行，无需 Apple Music 账号。

### 手写模型

从 GitHub 获取本分支后，`npm run build` 自动读取 `models/bihua`，核对 [大小与 SHA-256](v2/weights.json)，将原始字节和署名写到 `dist2/private`。为了适应宿主单文件 16 MiB 的限制，full6 按顺序分成两段，own2 保持一段。加载时会在本机拼回原件并再次校验。验证笔画渲染需要支持 WebGPU 的显卡。

    node v2/verify.mjs
    npm run gpu
    npm run immersive
    npm run modes

`v2/package-local.mjs` 导出的精简源码和插件 ZIP 会排除所有权重及 `private` 目录。使用精简源码时，构建后可运行 `node v2/user-models.mjs "本机原始文件所在目录"`，读取其中的 `strokes-full6-wgsl.bin` 和 `strokes-own2-wgsl.bin`。使用精简插件更新前请备份并保留本机 `private` 目录。

构建完成后，可运行以下两项无声背景测试。第一项对照上游着色器和合成频谱，第二项通过本机测试桥操作成品页设置并检查画面、暂停和切换。截图与数值分别写入 `checks/v2/clear-bg-qa` 和 `checks/v2/background-ui`。

    node v2/clear-background-test.mjs
    node v2/background-effects-test.mjs

以下两项用合成封面和测试词验证预热、换曲、暂停重开、全屏切换和 WebGL 上下文恢复。点阵测试比较启用和隐藏像素层时的画面，结果写入 `checks/v2/latent-mixed/current`。

    node v2/warm-handoff-test.mjs
    node v2/latent-pixel-test.mjs

## 可重复对照

将环境变量 FOLIA_ASAR 指向本人已有的官方 Folia 0.8.6 的 resources/app.asar。准备好本机模型后运行以下命令。完整抓帧会占用数 GB 空间。各测试使用临时浏览器配置、仅监听本机的测试桥和模拟信号，绝不能对公网开放。对照脚本只挂载归档的 dist/，另核对 package.json 版本和整个归档的 SHA-256，不修改应用文件。

    node v2/compare.mjs normalFinal 1440 60 1
    node v2/compare.mjs handFinal 1440 60 1
    node v2/compare.mjs handType 1440 60 1
    node v2/compare.mjs handKai 269 60 1
    node v2/show.mjs normalFinal handFinal
    node v2/show.mjs normalFinal handKai
    node v2/style-audit.mjs
    node v2/cadence-audit.mjs
    node v2/report.mjs

官方 OBS 前端和插件在独立浏览器进程里接受同一份测试词和合成频谱，时间、随机种子和动画帧受测试脚本控制。手写对照提供与原版接口一致的本机权重读取绑定，等待笔画预热后采样。测试仅隐藏插件自己的设置按钮，不屏蔽渲染区域。每帧按 RGB 像素比较，同时记录字符框、光晕不透明度与 SVG 遮罩签名。测试用 v2/tape.mjs 把原生动画 startTime 与 requestAnimationFrame 映射到同一虚拟时间，避免两个浏览器的启动时间影响结果。真实播放器不注入测试时钟。插件和原版使用的输入结构不同，两路各自转换。结果写入 checks/v2/take-*/summary.json 和 table.json。每次采样都会记录入口文件的 SHA-256。生成报告前需要完成四组采样、npm run modes 和 node v2/style-audit.mjs。最后一项以 800 × 450、30 帧每秒对照全部 20 种样式，各取 7 个同一时间点。点击报告里的样式图即可查阅这些画面。流光另有上方四组 60 帧每秒的连续测试。帧率审计还会对比 30、60、120 赫兹和 60 限 30 帧四组，逐一检查字框、字体、光晕、词状态和时间。60 限 30 帧按实际获准显示的时刻与 30 赫兹原版比较。入口文件或测试时钟变动后需要重新采样。雾笺会等两端都移除首帧待绘制标记后再推进歌词。如需额外记录异步着色器编译期间的表现，在环境变量 FOLIA_STYLE_COLD=1 下单独运行 node v2/style-audit.mjs nebbia 后清除该变量，报告会另附首次启动对比。报告中“字框一致”只描述文本内容与几何位置。为减轻放大时的边缘锯齿，文字在显示尺寸上绘制，像素级结果另行统计。handType 单独关闭了双方动态背景并设相同暗色底，便于隔离文字层。该测试不能测量显卡首帧开销、声卡、显示器、网络或实际歌曲的音画延迟。

## 能力边界

20 种歌词样式和 5 类本地背景来自原项目。静止样式无独立参数面板。AM-Light 的音频桥提供进度和频谱，不提供 Folia 本机播放器完整的分轨数据、预取队列和播放器扩展。单行时间歌词由 Folia 推算字间隔。实际逐字时间、翻译、音译和和声依赖宿主返回的内容。笔画第一次计算或切换字形时可能暂时使用常规字形，遇到不支持 WebGPU 的环境会保留普通流光。外部视频图层及远端扩展未接入。

源代码及第三方作品按包内 LICENSE、NOTICE.txt 和附带的授权文件使用，修改日期为 2026-12-28。AM-Light 桥接脚本遵循 MIT。AnimCJK 衍生数据使用随附协议，字体和图形作品各自保留原授权。

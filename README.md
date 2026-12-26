<div align="center">
  <img src="crates/hoverdict-ui-slint/ui/icons/app-icon.png" width="84" height="84" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p>基于 <b>Rust + Slint 原生 GUI</b> 的轻量桌面翻译与生词复习工具<br/>悬浮 OCR 取词 · 划词/截图原地覆盖翻译 · 多引擎对照 · 生词本与刷词复习</p>
  <p>
    <a href="https://github.com/IOputting/HoverDict/releases"><img src="https://img.shields.io/github/v/release/IOputting/HoverDict?color=2563eb&label=Release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-blue.svg" alt="License: GPL-3.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS%20(Experimental)-4b5563" alt="Platform" />
  </p>
</div>

> 本意是想在Ubuntu上实现类似[Easydict](https://github.com/tisfeng/easydict)的鼠标悬停翻译、划词翻译等功能。后来ai神力，rust改写，干脆就适配了三个系统，目前测试了运行还不错的有Ubuntu24.04和Windows11。这段话应该是这个项目唯一我手敲的了吧 [&](docs/叽叽喳喳.md)

> /眩晕瘫坐，让[爱](https://zh.wikipedia.org/wiki/%E4%BA%BA%E5%B7%A5%E6%99%BA%E8%83%BD)重构了下，不用tauri2了 于是发布0.2 ([纯 RRRRust 开发，原生 UI。没有 Java，没有 Electron，没有 Tauri，没有 .NET。](https://b.cubk.cn/))
>
> 0.4来喽，支持更换OCR引擎为PP-OCRv6 tiny/small `可能`带来更高的覆盖准确率

> **兼容说明**：目前已在 **Windows 11** 与 **Ubuntu 24.04（Wayland）** 实机测试；macOS 及其他 Linux 发行版已提供适配与构建产物，暂未实机验证，欢迎反馈。

---

## 体积与资源占用（Windows 11 实测）

<sub>具体数值会随系统环境、启用服务数量与使用场景有所波动。</sub>

<table>
  <tr>
    <td width="34%" align="center">
      <b>单文件体积（13.6 MB）</b><br/><br/>
      <img src="docs/perf-binary-size.png" alt="Windows 单文件体积 13.6 MB" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>后台待机（3.7 MB · 0% CPU）</b><br/><br/>
      <img src="docs/perf-idle-ram.png" alt="后台待机内存 3.7 MB" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>活跃查词（22.9 MB · 0% CPU）</b><br/><br/>
      <img src="docs/perf-active-ram.png" alt="活跃查词内存 22.9 MB" width="100%" />
    </td>
  </tr>
</table>

---

## 功能演示

<table>
  <tr>
    <td width="56%" align="center">
      <b>网页整页 OCR 原地覆盖翻译</b><br/>
      <sub>按段落、侧栏与横幅自动分块，采样局部底色在原文位置覆盖译文</sub><br/><br/>
      <img src="docs/demo-ocr.gif" alt="网页 OCR 原地覆盖翻译演示" width="100%" />
    </td>
    <td width="44%" align="center">
      <b>PDF 技术文档双栏原地覆盖</b><br/>
      <sub>保留双栏排版与电路图原貌，按住 <code>Space</code> 随时透视对照原文</sub><br/><br/>
      <img src="docs/demo-ocr-pdf.gif" alt="PDF 技术文档 OCR 原地覆盖演示" width="100%" />
    </td>
  </tr>
</table>

<br/>

<table>
  <tr>
    <td width="50%" align="center">
      <b>鼠标悬浮 OCR 取词</b><br/>
      <sub>本地静默识别并弹出释义卡片，支持点击词头就地修改重查与一键 <code>★</code> 收藏</sub><br/><br/>
      <img src="docs/demo-hover.gif" alt="悬浮 OCR 取词演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>划词 / 双击原地贴片翻译</b><br/>
      <sub>选中文字后轻按 <code>Ctrl</code> 或点击「译」图标，自动过滤选区蓝底原地覆盖</sub><br/><br/>
      <img src="docs/demo-select.gif" alt="划词原地翻译演示" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <b>主翻译窗 · 多引擎对照与例句</b><br/>
      <sub>词典 / 机翻 / AI 分流、按需展开、双击反查与持久化历史记录导航</sub><br/><br/>
      <img src="docs/demo-drag.gif" alt="主翻译窗多引擎演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>生词本 · 卡片刷词复习</b><br/>
      <sub><code>Space</code> 揭晓并朗读、正反向记忆、不熟词短间隔重现与一键重刷</sub><br/><br/>
      <img src="docs/demo-flashcard.gif" alt="生词本刷词复习演示" width="100%" />
    </td>
  </tr>
</table>

---

## 界面预览

<table>
  <tr>
    <td width="50%" align="center">
      <b>浅色主题</b><br/><br/>
      <img src="docs/theme-light.png" alt="浅色模式预览" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>深色主题</b><br/><br/>
      <img src="docs/theme-dark.png" alt="深色模式预览" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <b>OCR 设置 · 引擎与模型按需混搭</b><br/>
      <sub>支持系统 OCR 与本地 PP-OCRv6（ONNX Runtime CPU）按需下载、一键删除，三大场景各自独立配置 Tiny / Small 组合</sub><br/><br/>
      <img src="docs/settings-ocr.png" alt="OCR 设置界面预览" width="76%" />
    </td>
  </tr>
</table>

---

## 核心特性

- **全场景原地覆盖**：网页、PDF 论文/数据手册、英文软件界面、图片、电子书等任意屏幕区域均可框选（或划词）翻译；自动按段落、分栏与表格切块，采样局部底色与对比字色，支持多屏精确定位、电路/孔阵图形保护；对于框体过窄而保留原图的块，默认保留极淡下划线与角点提示，**单击即可展开清晰译文、再单击关闭**（状态栏亦支持一键全部展开/收起），按住 `Space` 或眼睛按钮随时透视原文。
- **可选截图公式保护（实验）** 在 **设置 → OCR 设置 → 引擎与模型下载管理** 下载 [Pix2Text-MFD](https://huggingface.co/breezedeus/pix2text-mfd)（44.6 MB），缺少 ONNX Runtime 时会一并安装。系统 OCR 用户无需下载 PP-OCR。下载后在「截图公式保护」分别为原地覆盖和文字提取选择模式，默认均关闭。推荐先试“仅独立公式”，行内模式可能误遮短词。仅定位公式，不输出 LaTeX。原地覆盖保留公式，尝试用编号占位符一起翻译同一行内公式两侧的正文。占位符缺失、重复、乱序或拆分后某段没有正文时，自动回退到分段翻译。空间不足时优先在安全空白区域换行，仍放不下可点击展开，提取与迷你窗口略过公式，纯公式截图不会写入空剪贴板。悬停取词不加载检测器。启用后会增加截图处理耗时及内存，检测失败时停止本次操作并提示。关闭两项可释放公式会话，删除模型可回收磁盘空间。
- **目录与技术文档覆盖** 印刷目录中检测到连续点线和页码时，每行单独翻译，长标题可借用点线区域。纯数值单位行保留原图，混合正文尝试保护频率、电平、型号等内容。以上处理自动生效，不需要下载额外组件。
- **系统 OCR + 可选 PP-OCRv6（ONNX Runtime CPU）**：开箱即用系统原生 OCR，同时支持在 **设置 → OCR 设置** 按需下载 **PP-OCRv6**（`Tiny / Small` 检测与识别模型支持并发下载与自由混搭，例如 `Tiny Det + Small Rec`，覆盖 50 语种、显著增强中文与多语种识别）；**截图覆盖翻译、截图提取文字、悬停取词**三大场景可各自独立指定 OCR 引擎与模型组合；动态加载运行库零静态体积膨胀，支持闲置自动释放内存与一键清空删除。
- **本地离线悬浮 OCR 取词**：悬停单词（可配 `Ctrl` / `Alt` / `Shift` 或免修饰键）即可本地取词；针对中英混排、代码驼峰/下划线标识符、桌面图标与高分屏缩放专项优化，支持点击词头编辑重查、本地缓存及可选多源拼写纠错。
- **灵活的划词触发**：提供 4 种触发方式（图标 + 快捷键 / 仅「译」图标 / 仅快捷键 / 关闭），支持单修饰键触发、防组合键误触及应用黑名单。
- **多引擎对照 & 自定义 AI**：内置 Bing 词典、有道词典、Google / Bing 翻译、Free Dictionary、MyMemory、DeepL / DeepLX，并支持接入任意 OpenAI 兼容模型（DeepSeek、OpenAI、Gemini、Ollama 等）流式输出；各服务支持独立开关、词/句分流、拖拽排序与测速，批量覆盖翻译支持单条缓存与自适应延迟对冲加速。
- **生词本、历史与刷词复习**：跨窗口实时同步 `★` 收藏与持久化查词历史；内置卡片刷词（筛选、薄弱优先/乱序、正反向记忆、揭晓朗读、不熟词重现），支持一键导出 **Anki (`.tsv`) / CSV / Markdown**。
- **日常细节**：PDF 去句中断行、代码标识符拆分、翻译后自动复制、跟随鼠标弹出、浅/深色/跟随系统主题、网络代理、在线/本机离线朗读模式切换，以及带 **Minisign Ed25519 签名验证** + SHA-256 校验的应用内更新。

---

## 安装与卸载

可在 [Releases](https://github.com/IOputting/HoverDict/releases) 手动下载压缩包，也可使用下面的安装命令。实验分支请使用同一构建包里的卸载脚本。

### Windows（PowerShell）

开箱即用，自带系统原生 OCR。

**安装：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install | iex
```

**卸载：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall | iex
```

### Linux / macOS

Linux（Ubuntu / Debian 示例）需先安装基础依赖；macOS 自带 Apple Vision OCR 无需额外依赖：

```bash
sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
```

**安装：**
```bash
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install | bash
```

**卸载：**
```bash
# 退出程序，在本实验构建的解压目录运行
./uninstall.sh --dry-run
./uninstall.sh --apply
# 如需同时删除配置、历史、生词本、模型缓存和当前配置引用的钥匙串凭据，
# 请用下一行代替上面的 --apply。两个清理选项可以分别使用。
# ./uninstall.sh --apply --purge-data --purge-credentials
```

卸载脚本默认只预览。优先识别同目录的程序，其次查找 `~/.local/bin/hoverdict`，可用 `HOVERDICT_INSTALL_DIR` 指向受信任的实际目录。多份安装共享启动项、配置和凭据。只删数据可能留下无法再从配置定位的凭据，只删凭据不会删除配置中已有的明文密钥。旧版程序、手工快捷键和已经移除的服务请单独检查。

### 单修饰键和翻译窗口

划词和双击翻译可以与悬浮 OCR 共用同一个修饰键，例如 `Ctrl`。**有选中文字时优先翻译选区**，长按也一样。没有读到选区时，按住并停稳鼠标才会触发悬浮取词。共用键在悬浮触发前松开，即使超过 650 ms 也会检查选区。已触发长按的按键在松开时不会重复翻译。

划词和双击翻译的最短按住时间为 0–500 ms（默认 0）。未共用按键时，超过 650 ms 不再视作轻按。悬浮 OCR 的按住时间为 260–3000 ms（默认 260）。共用修饰键时，刚划词后悬浮至少等待 650 ms，并给划词阈值留出至少 150 ms 的松键时间。经常使用 Ctrl+C 时可先试划词 150 ms、悬浮 500 ms。等待期间按其他键会取消本次单键取词。

截图覆盖翻译遇到公式或技术参数时，会先验证译文中的占位符。校验失败会尝试其他可用服务，随后按需分段翻译，并继续保护数值和单位。系统 OCR 每次截图最多额外识别 16 个公式旁的文字片段。超出上限或识别不完整的行会保留原图并提示，可缩小截图范围或使用 PP-OCR。

展开或重试翻译时，本次查询保留当前服务顺序。结果完成后定位到最近点击的服务，下一次查询恢复原排序设置并从顶部开始。

<details>
<summary>Linux Wayland 与 macOS 权限说明</summary>

- **Linux Wayland**：GNOME Wayland 首次使用悬浮/截图 OCR 会弹出一次「共享屏幕」授权，勾选所有显示器后会保存恢复令牌（重启无需重复授权）；若需在 Wayland 下使用修饰键悬停，可在托盘菜单点击「授权悬停取词权限」。窗口层在检测到 `DISPLAY` 时默认通过 XWayland 运行以保证跨屏绝对坐标与弹窗置顶稳定，静默截屏仍走原生 PipeWire Portal，托盘采用纯 Rust `ksni`。
- **macOS 实验构建**的主程序与 Vision 助手以 12.0 为部署目标。ARM64 按需下载的 ONNX Runtime 1.23.2 标注最低 13.4，低版本建议使用系统 Vision。部署目标不代表最低版本已经实机验收。Intel 包由 ARM 主机交叉编译。
- **macOS**：首次运行需在 **系统设置 → 隐私与安全性** 中允许 **辅助功能** 与 **屏幕录制**。鼠标拖动和双击仅通过辅助功能读取选区。应用不提供选区时，可以显式使用划词翻译组合快捷键。复制回退会检查前台进程、备份剪贴板并核对变更次数，无法区分所有并发复制，处理敏感内容时建议使用黑名单。框选限定在起始显示器，Esc 或右键取消。助手不可用时使用系统框选，缺少位置时在翻译窗口显示结果。

</details>

---

## 快捷键速查

| 场景 | 快捷键 | 功能 |
| :--- | :--- | :--- |
| 全局 | `Ctrl + Alt + N` | 显示 / 隐藏主翻译窗口 |
| 全局 | `Ctrl`（选中文字后轻按） | 划词与双击翻译 |
| 全局 | `Ctrl + Shift + Z` | 框选截图 OCR 翻译（原地覆盖） |
| 全局 | `Ctrl + Alt + Z` | 静默 OCR 截图并复制文字 |
| 全局 | 悬停 + `Ctrl`（或设为「无」） | 鼠标悬浮 OCR 取词 |
| 覆盖层 | `Space`（按住） | 暂时隐去译文与工具栏，对照原文 |
| 覆盖层 | 左键单击保留原图块 / 状态栏 | 展开或收起保留原图处的清晰译文浮层 |
| 主翻译窗 | `Ctrl + 1..9` | 复制第 1..9 个译文并收起 |
| 主翻译窗 | `← / →` 或 `Alt + ← / →` | 切换上一条 / 下一条查词历史 |
| 刷词复习 | `Space` / `R` / `S` | 揭晓并朗读（再按重听）/ 重听 / 跳过 |
| 刷词复习 | `1` 或 `←` / `2` 或 `→` 或 `Enter` | 不熟（稍后重来）/ 记住了（复习次数 +1） |
| 通用 | `Esc` | 收起主翻译窗 / 覆盖层 / 悬停窗 |

> 全局快捷键均可在 **设置 → 快捷键** 自定义（录入期间自动暂停全局热键与悬停取词）。

---

## 隐私与安全说明

- **本地优先、无账号、无遥测**：OCR 识别（系统原生 Windows `Windows.Media.Ocr` + UIA / macOS Apple Vision / Linux Tesseract，以及可选本地运行的 ONNX Runtime CPU + PP-OCRv6）、生词本、查词历史、配置与缓存均在本地完成。
- **外部网络请求**：仅在查词翻译（可关闭在线服务仅用本地 Ollama）、在线朗读（优先词典音频或 Google TTS，**设置 → 常规**支持切换「仅本机离线语音」；仅启用本地服务时自动改用本机语音不联网）、已启用在线服务的启动连接预热（不含查询文本）、手动下载可选的 ONNX Runtime / PP-OCRv6 / Pix2Text-MFD 组件、手动开启试验性拼写纠错、获取自定义 AI 站点图标，以及在 **设置 → 网络与关于** 点击检查更新（启动静默更新默认关闭，更新包经 Minisign Ed25519 + SHA-256 校验）时发起。
- **API Key 存储**：Windows 使用 Win32 DPAPI 加密；Linux / macOS 优先存入系统钥匙串（Secret Service / Keychain），不可用时回退至 `0600` 权限文件并在设置页标明。

---

## 从源码构建

三 Crate Cargo 工作区：`crates/hoverdict-core`（核心引擎、OCR、平台钩子与业务流，零 GUI 依赖）、`crates/hoverdict-ui-slint`（Slint 原生界面）、`crates/hoverdict-app`（主入口、系统托盘与本地 IPC）。

- **Linux 开发依赖（Ubuntu / Debian 示例）**：
  ```bash
  sudo apt install libunwind-dev libdbus-1-dev pkg-config libfontconfig1-dev \
    libxkbcommon-dev libx11-dev libwayland-dev libgstreamer1.0-dev \
    libgstreamer-plugins-base1.0-dev
  ```
- **检查、测试与编译**：
  ```bash
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --release -p hoverdict
  ```

---

## 致谢与第三方组件声明

- **[Pix2Text-MFD](https://huggingface.co/breezedeus/pix2text-mfd/tree/fc3797af79391c32ed0d56f8b5f437b5a49271be)** 提供可选公式定位模型。程序不内置权重。模型卡与 ONNX 文件元数据的许可标注有差异，再分发前请向上游核实。
- **[PaddleOCR / PP-OCRv6](https://github.com/PaddlePaddle/PaddleOCR)**（Apache-2.0）：提供可选按需下载的 PP-OCRv6 Tiny / Small ONNX 多语种文字检测与识别模型（来自 [PaddlePaddle Hugging Face](https://huggingface.co/PaddlePaddle) 官方仓库）。
- **[ONNX Runtime](https://github.com/microsoft/onnxruntime)**（MIT）与 **[ort](https://github.com/pykeio/ort)**（MIT / Apache-2.0）：提供可选动态加载的本地 CPU 推理运行库与 Rust 绑定。
- **[Slint](https://slint.dev/)**（GPL-3.0）：提供原生跨平台 GUI 界面框架。
- **[Tesseract OCR](https://github.com/tesseract-ocr/tesseract)**（Apache-2.0）：Linux 平台默认本地 OCR 引擎支持。

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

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

https://github.com/user-attachments/assets/d9b819cb-07e7-4370-8046-a917bd6914df

> 本意是想在Ubuntu上实现类似[Easydict](https://github.com/tisfeng/easydict)的鼠标悬停翻译、划词翻译等功能。后来ai神力，rust改写，干脆就适配了三个系统，目前测试了运行还不错的有Ubuntu24.04和Windows11。这段话应该是这个项目唯一我手敲的了吧 [&](docs/叽叽喳喳.md)

> /眩晕瘫坐，让[爱](https://zh.wikipedia.org/wiki/%E4%BA%BA%E5%B7%A5%E6%99%BA%E8%83%BD)重构了下，不用tauri2了 于是发布0.2 ([纯 RRRRust 开发，原生 UI。没有 Java，没有 Electron，没有 Tauri，没有 .NET。](https://b.cubk.cn/))
>
> 0.4来喽，支持更换OCR引擎为PP-OCRv6 tiny/small `可能`带来更高的覆盖准确率和`一定`带来更大的内存占用和更长的识别时间

> **平台支持**：已在 **Windows 11** 和 **Ubuntu 24.04（Wayland）** 实机测试；**macOS 目前仍为实验性支持，尚未在真机上验证过**（其他 Linux 发行版也尚未逐一实测），欢迎体验并提 Issue 反馈。

---

## 体积与资源占用（Windows 11 实测）

<sub>实际占用会随系统环境、开启的翻译服务数量和使用场景有所浮动。</sub>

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
      <sub>自动按段落、侧栏和横幅分块，取局部底色把译文直接贴回原文位置</sub><br/><br/>
      <img src="docs/demo-ocr.gif" alt="网页 OCR 原地覆盖翻译演示" width="100%" />
    </td>
    <td width="44%" align="center">
      <b>PDF 技术文档双栏原地覆盖</b><br/>
      <sub>保留双栏排版与电路图原貌，按住 <code>Space</code> 随时透视看原文</sub><br/><br/>
      <img src="docs/demo-ocr-pdf.gif" alt="PDF 技术文档 OCR 原地覆盖演示" width="100%" />
    </td>
  </tr>
</table>

<br/>

<table>
  <tr>
    <td width="50%" align="center">
      <b>鼠标悬浮 OCR 取词</b><br/>
      <sub>本地静默识词并弹出释义卡，支持点击词头直接改词重查、一键 <code>★</code> 收藏</sub><br/><br/>
      <img src="docs/demo-hover.gif" alt="悬浮 OCR 取词演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>划词 / 双击原地贴片翻译</b><br/>
      <sub>选中文字后按划词快捷键或点「译」图标，自动过滤选区蓝底原地覆盖</sub><br/><br/>
      <img src="docs/demo-select.gif" alt="划词原地翻译演示" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <b>主翻译窗 · 多引擎对照与例句</b><br/>
      <sub>词典 / 机翻 / AI 自由搭配，支持按需展开、双击反查和查词历史切换</sub><br/><br/>
      <img src="docs/demo-drag.gif" alt="主翻译窗多引擎演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>生词本 · 卡片刷词复习</b><br/>
      <sub><code>Space</code> 翻面并朗读、中英双向记忆，不熟词短间隔重现</sub><br/><br/>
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
      <b>OCR 设置 · 按场景自由搭配引擎与模型</b><br/>
      <sub>截图翻译、提取文字、悬停取词三个场景可分别选系统 OCR 或本地 PP-OCRv6（Tiny / Small 自由混搭）</sub><br/><br/>
      <img src="docs/settings-ocr.png" alt="OCR 设置界面预览" width="76%" />
    </td>
  </tr>
</table>

---

## 核心特性

- **截图 / 划词原地覆盖翻译**：网页、PDF 论文、数据手册、英文软件界面、图片、电子书都能直接框选或划词翻译。程序会自动按段落、分栏、表格和目录分块，取局部底色把译文盖回原文位置，并尽量避开电路图、图标和型号/数值参数。空间实在塞不下的地方会先保留原图并画一条细下划线，**点击即可展开完整译文、再点收起**；按住 `Space` 或点眼睛按钮可以随时透视对照原文。
- **鼠标悬浮 OCR 取词**：鼠标停在单词上即可本地识词查义，支持按住修饰键（`Ctrl` / `Alt` / `Shift`）触发，也支持按 **`Ctrl + Alt + H`** 随时开关「纯悬停免按键取词」（按设置里的「鼠标悬停时长」自动触发，切换时屏幕底部轻量化浮层提示不打扰）。针对中英混排、代码驼峰/下划线命名和高分屏做了适配，点击词头可直接修改重查。
- **系统 OCR + 可选本地 PP-OCRv6**：默认直接用系统自带 OCR，开箱即用不占空间；需要更高中文或多语种准确率时，可以在 **设置 → OCR 设置** 按需下载本地 **PP-OCRv6**（`Tiny / Small` 模型可自由混搭，例如 `Tiny Det + Small Rec`）。截图覆盖、文字提取、悬停取词三个场景各自独立配置，闲置会自动释放内存，不用时也能一键删掉。
- **截图公式保护（可选，实验性）**：在 **设置 → OCR 设置** 下载 Pix2Text-MFD（约 44.6 MB，如缺 ONNX Runtime 会一并自动下载）即可启用。开启后截图翻译和文字提取会自动跳过数学公式，避免把公式翻乱；默认关闭，建议优先选「仅独立公式」（行内公式偶尔会误框短词）。
- **多种划词触发方式**：支持「图标 + 快捷键 / 仅『译』图标 / 仅快捷键 / 关闭」四种模式，支持单个修饰键轻按触发、防误触时长调节，以及按应用进程设置黑名单；Windows 下内置 UIA + 终端安全剪贴板回退，兼容浏览器、Electron、PDF、WPS、Qt 等常见应用。
- **鼠标手势（可选）**：默认关闭（零开销）；可在 **设置 → 鼠标手势** 开启右键或中键拖拽手势（Windows 右键短按自动原样透传右键菜单），支持选中文字后向右一划直接翻译、向上一划开关免按键悬停取词等动作自定义。
- **多引擎对照 & 自定义 AI**：内置 Bing 词典、有道词典、Google / Bing 翻译、Free Dictionary、MyMemory、DeepL / DeepLX，也可接入任意 OpenAI 兼容接口（DeepSeek、OpenAI、Gemini、本地 Ollama 等）流式输出。支持按单词/句子分流、拖拽排序和一键测速。
- **生词本、历史记录与刷词复习**：悬停卡和主窗口同步 `★` 收藏与查词历史；内置卡片刷词（薄弱优先/乱序、正反向记忆、朗读、不熟词稍后重现），支持导出 **Anki (`.tsv`) / CSV / Markdown**。
- **顺手的日常细节**：PDF 自动去断行、代码变量名自动拆分、译后自动复制、窗口跟随鼠标、浅/深色及跟随系统主题、网络代理、在线/离线朗读切换，以及带签名校验的应用内更新。

---

## 安装与卸载

可以直接前往 [Releases](https://github.com/IOputting/HoverDict/releases) 手动下载压缩包解压即用，也可以用下面的一键脚本安装。

### Windows（PowerShell）

开箱即用，默认使用 Windows 系统自带 OCR，无需额外依赖。

**安装：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install | iex
```

**卸载**

请先从托盘退出 HoverDict。默认只移除本次安装的程序、匹配的快捷方式与自启动项，保留生词本、历史、设置和模型。自定义安装请使用安装时的 HOVERDICT_INSTALL_DIR。
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall | iex
```

本地运行 `./scripts/uninstall.ps1 -WhatIf` 可预览。仅在备份后显式追加 `-RemoveUserFiles` 才移除 config.json、vocab.json 和 history.json。缓存、模型和备份文件需自行检查。自定义路径的旧版安装如没有安装记录或对应快捷方式，请先核实程序路径并手动移除程序文件。

### Linux

Ubuntu / Debian 请先装基础依赖：

```bash
sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
```

**安装：**
```bash
installer="$(curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh)" && bash -c "$installer"
```

**卸载：**
```bash
# 先退出 HoverDict，在安装目录或解压目录运行：
./uninstall.sh --dry-run   # 先预览将要删除的文件（不会真的删）
./uninstall.sh --apply     # 确认无误后执行卸载

# 如果要把配置、生词本、历史、模型缓存和钥匙串里的 API Key 也一并清空，可追加参数：
# ./uninstall.sh --apply --purge-data --purge-credentials
```

> 如果你是手动放到自定义目录的，执行前加 `HOVERDICT_INSTALL_DIR=/你的目录` 即可。

### macOS（实验性，尚未实机验证）

> **注意**：macOS 版本目前**尚未经过真机测试**，属于实验性适配。如果你手上有 Mac 愿意帮忙尝鲜，遇到任何问题都欢迎直接提 Issue。

- **手动安装**：去 Releases（或对应分支的 GitHub Actions 构建产物）下载对应芯片的包——Apple Silicon（M 系列）选 `macos-arm64`，Intel 选 `macos-x86_64`。打开 DMG 后把 `HoverDict.app` 拖入「应用程序」即可；升级或卸载前请先彻底退出旧进程。
- **首次打开拦截**：由于未购买 Apple 开发者证书公证，首次运行可能会被系统拦截，请在确认安装包来源后按 macOS 常规方式在「隐私与安全性」中允许运行。
- **权限配置**：首次使用需在 **系统设置 → 隐私与安全性** 中授权：
  - **辅助功能**：用于划词与双击取词
  - **屏幕录制**：用于悬浮取词与截图 OCR
  - 可以在软件的 **设置 → 取词设置** 里直接查看权限状态；授权后若未立即生效，退出重启一次即可。
- **系统版本**：主程序要求 **macOS 12.0+**；如果打算额外下载本地 PP-OCRv6 / ONNX Runtime，ARM64 需 **macOS 13.4+**（更低版本直接用系统 Vision OCR 即可）。

<details>
<summary>Linux Wayland 权限与使用补充</summary>

- **截屏授权**：GNOME Wayland 首次使用悬浮/截图 OCR 会弹出一次系统「共享屏幕」窗口，勾选所有显示器后会自动记住，以后重启无需再点。如果换了显示器导致某块屏没授权，可在 **设置 → 取词设置** 点击「重新授权多屏静默截屏」。
- **修饰键悬停**：Wayland 下需要把当前用户加入 `input` 组才能监听全局修饰键，可在系统托盘菜单里点「授权悬停取词权限」，注销重登后生效。
- **窗口定位**：有 `DISPLAY` 时界面默认走 XWayland 以保证多屏弹窗定位准确，静默截屏仍走 PipeWire Portal。

</details>

---

## 使用小贴士

- **快速开关「纯悬停取词」**：看英文论文或长文章时不想一直按着 `Ctrl`，直接按 **`Ctrl + Alt + H`** 就能切到免修饰键悬停模式（鼠标停稳达到设置里的「鼠标悬停时长」自动查词）；看完再按一次即可切回原来的修饰键模式。
- **划词与悬停共用同一个修饰键**：默认都是 `Ctrl` 时，**有选中文字会优先翻译选区**，没选中文字且鼠标停稳才会触发悬停 OCR。如果平时按 `Ctrl + C` 偶尔会误触，可以在 **设置 → 取词设置** 里把「单键触发延迟」适当调长一点（例如划词 150 ms、悬停 500 ms）；按住期间按了其他键会自动取消。
- **公式或复杂排版识别不全时**：如果某块区域未能完整识别，程序会先保留原图并提示，可以缩小框选范围重试，或者在 **设置 → OCR 设置** 切到本地 **PP-OCRv6**。

---

## Windows 游戏模式

在 **设置 → 游戏模式** 开启，输入游戏进程名（如 `AI.exe`），或从运行中的窗口添加。默认关闭。仅匹配前台窗口，切出、退出或关闭模式时清理译文、未完成任务和临时区域。建议先用普通窗口模式在游戏菜单测试，按键和原始鼠标输入仍可能被游戏响应。

- **接管提示** 游戏进入前台后，画面下方会显示 4 秒提示和引擎名称。游戏模式使用金色选框，画面不会整体变暗。如看到全屏变暗，请按 Esc 取消。
- **截图引擎** 默认 DXGI 按需读取单个横屏的可见选区。程序会检查焦点和部分遮挡，但选区内的通知或其他浮窗仍可能被识别并发送给翻译服务。需要只捕获游戏窗口时改选 WGC。两种引擎均不自动切换。
- **普通截图保护** 默认开启。名单中有游戏进程运行时，禁止普通全屏框选，即使暂时切到桌面。进程退出后自动恢复。若需切出游戏使用桌面截图，可单独关闭这个选项。
- **悬停** 沿用取词设置和应用黑名单。与划词共用单个修饰键时，轻按也能取词。游戏中暂停划词探测、鼠标手势和模拟复制。译文浮层不主动获取焦点，点击可穿透，6 秒后隐藏。
- **诊断** 游戏模式默认写入 `%LOCALAPPDATA%\HoverDict\cache\game.log`，可关闭。只记录时间、引擎和步骤，达到 256 KiB 后重新记录。`hud.above_game` 表示 Windows 窗口顺序正确，`hud.obscured` 表示置顶重试后仍未通过检查。若框选提示未通过检查，程序会取消这次框选，避免误拦截鼠标点击。
- **截图翻译** 默认每次按 `Ctrl+Shift+Z` 都重新框选，松开左键翻译。按 `Esc` 取消，20 秒未完成自动取消。选择「记住选区，按键刷新」后，按 `Esc` 清除旧选区，再按快捷键即可重新框选。旧配置保留已选模式。
- **原地覆盖** 与普通 OCR 共用原地覆盖开关。开启后按文字块匹配原文位置和颜色，空白区域保持透明，12 秒后隐藏。关闭时保留画面下方的 6 秒译文卡。两种显示方式都可按 `Esc` 提前关闭。
- **锁定鼠标的游戏** 可选「画面底部字幕区」，直接识别下三分之一中央 80% 的区域。按键触发，无需拖动或持续录屏。
- **静默 OCR** 默认 `Ctrl+Alt+Z`，按同样的区域规则识别并写入剪贴板。正常翻译仅把识别文本交给配置的翻译服务，截图不落盘。

Windows 可能显示系统捕获边框。独占全屏、受保护内容或权限受限的窗口可能无法捕获。匹配游戏后，捕获失败不会回退到桌面截图框。游戏模式无法保证游戏不掉帧或不崩溃。

## 快捷键速查

| 场景 | 默认快捷键 | 功能 |
| :--- | :--- | :--- |
| 全局 | `Ctrl + Alt + N` | 显示 / 隐藏主翻译窗口 |
| 全局 | Windows / Linux：`Ctrl`（选中文字后轻按）<br/>macOS 新装：`⌃⌥T` | 划词与双击翻译（新装默认原地覆盖，可在设置中关闭） |
| 全局 | `Ctrl + Alt + D` | 划词查词（选中单词直接弹出词典卡片） |
| 全局 | `Ctrl + Shift + Z` | 框选截图 OCR 翻译（新装默认原地覆盖，可在设置中关闭） |
| 全局 | `Ctrl + Alt + Z` | 静默 OCR 截图并复制文字 |
| 全局 | **`Ctrl + Alt + H`** | **开启 / 关闭免修饰键悬停取词（按鼠标悬停时长触发）** |
| 全局 | 按住 `Ctrl` + 鼠标悬停（或开启免修饰键） | 鼠标悬浮 OCR 取词 |
| 覆盖层 | 按住 `Space` | 暂时隐藏译文与工具栏，透视对照原文 |
| 覆盖层 | 左键单击下划线原图块 / 顶部状态条 | 展开或收起保留原图处的清晰译文浮层 |
| 主翻译窗 | `Ctrl + 1..9` | 复制第 1..9 个服务的译文并收起窗口 |
| 主翻译窗 | `← / →` 或 `Alt + ← / →` | 切换上一条 / 下一条查词历史 |
| 刷词复习 | `Space` / `R` / `S` | 揭晓并朗读（再按重听）/ 重听 / 跳过 |
| 刷词复习 | `1` 或 `←` / `2` 或 `→` 或 `Enter` | 不熟（稍后重现）/ 记住了（复习次数 +1） |
| 通用 | `Esc` | 关闭当前主窗口 / 覆盖层 / 悬停卡片 |

> 所有全局快捷键均可在 **设置 → 快捷键** 自定义或清空（录入期间会自动暂停全局热键与取词）。

---

## 隐私与安全

- **本地优先、无账号、无遥测**：OCR 识别（系统 OCR 或本地 PP-OCRv6）、生词本、查词历史、配置和缓存都只存在本地。
- **只在以下情况联网**：
  - 调用你启用的在线词典/翻译/AI 服务（如果只启用本地 Ollama，查词全程离线）
  - 在线朗读（可在 **设置 → 常规** 切为「仅本机离线语音」；仅启用本地服务时自动走离线朗读）
  - 你手动下载可选的 PP-OCRv6 / ONNX Runtime / 公式保护模型，或开启拼写纠错、获取自定义 AI 站点图标时
  - 你手动检查更新或开启了自动检查更新时（自动检查默认关闭；更新包带 Minisign Ed25519 签名与 SHA-256 校验）
- **API Key 安全存储**：Windows 使用系统 DPAPI 加密；Linux / macOS 优先存入系统钥匙串（不可用时退回 `0600` 权限本地文件并在设置页提示）。

---

## 从源码构建

项目为三 Crate Cargo 工作区：`crates/hoverdict-core`（核心引擎、OCR、平台钩子与业务流，零 GUI 依赖）、`crates/hoverdict-ui-slint`（Slint 原生界面）、`crates/hoverdict-app`（主入口、系统托盘与本地 IPC）。

- **Linux 编译依赖（Ubuntu / Debian 示例）**：
  ```bash
  sudo apt install libunwind-dev libdbus-1-dev pkg-config libfontconfig1-dev \
    libxkbcommon-dev libx11-dev libwayland-dev libgstreamer1.0-dev \
    libgstreamer-plugins-base1.0-dev
  ```
- **检查、测试与构建**：
  ```bash
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --release -p hoverdict
  ```

---

## 致谢与第三方组件

- **[Pix2Text-MFD](https://huggingface.co/breezedeus/pix2text-mfd)**：提供可选的公式定位模型（软件不内置权重，按需下载）。
- **[PaddleOCR / PP-OCRv6](https://github.com/PaddlePaddle/PaddleOCR)**（Apache-2.0）：提供可选按需下载的 PP-OCRv6 Tiny / Small 多语种文字检测与识别模型（来自 [PaddlePaddle Hugging Face](https://huggingface.co/PaddlePaddle) 官方仓库）。
- **[ONNX Runtime](https://github.com/microsoft/onnxruntime)**（MIT）与 **[ort](https://github.com/pykeio/ort)**（MIT / Apache-2.0）：提供可选动态加载的本地 CPU 推理运行库与 Rust 绑定。
- **[Slint](https://slint.dev/)**（GPL-3.0）：提供原生跨平台 GUI 框架。
- **[Tesseract OCR](https://github.com/tesseract-ocr/tesseract)**（Apache-2.0）：Linux 平台默认本地 OCR 引擎支持。

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

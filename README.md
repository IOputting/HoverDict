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
      <b>OCR 设置 · 按场景自由搭配引擎与模型</b><br/>
      <sub>截图翻译、提取文字、悬停取词三个场景可各自选择系统 OCR 或本地 PP-OCRv6，支持 Tiny / Small 模型混搭</sub><br/><br/>
      <img src="docs/settings-ocr.png" alt="OCR 设置界面预览" width="76%" />
    </td>
  </tr>
</table>

---

## 核心特性

- **全场景原地覆盖**：网页、PDF 论文、数据手册、英文软件界面、图片、电子书等任意屏幕区域都可以框选（或划词）翻译。自动按段落、分栏与表格切块，采样局部底色在原文位置覆盖译文；遇到电路图、孔阵等图形会自动避开。实在放不下译文的地方会先保留原图，带淡淡的下划线提示，**点击即可展开完整译文、再点收起**（状态栏也支持一键全部展开/收起）；按住 `Space` 或点眼睛按钮随时透视原文。
- **截图公式保护（可选，实验）**：在 **设置 → OCR 设置** 下载 [Pix2Text-MFD](https://huggingface.co/breezedeus/pix2text-mfd)（44.6 MB，缺少 ONNX Runtime 时会自动一并安装）即可开启，不需要下载 PP-OCR 模型。开启后，截图翻译会尽量保留原图中的公式不乱翻，提取文字和迷你窗也会自动跳过公式。**原地覆盖**和**文字提取**可分别开关，默认关闭；推荐先用「仅独立公式」（「行内公式」有时可能误框短词）。关闭后会自动释放内存，删除模型可回收磁盘空间。
- **目录与技术参数友好**：遇到带点线和页码的印刷目录时，会自动按行对齐翻译，长标题可借用点线空间；遇到纯数值、单位、频率、型号等技术参数时会尽量保留原样。全部自动生效，无需额外下载。
- **系统 OCR + 可选 PP-OCRv6**：开箱即用系统原生 OCR，也可以在 **设置 → OCR 设置** 按需下载本地 **PP-OCRv6**（`Tiny / Small` 模型支持自由混搭，例如 `Tiny Det + Small Rec`，覆盖 50 种语言，中文和多语种识别更准）。**截图覆盖翻译、截图提取文字、悬停取词**三个场景可各自独立设置；运行库按需加载，不增加安装包体积，闲置自动释放内存，不用时可一键删除。
- **本地离线悬浮 OCR 取词**：鼠标悬停单词（可配 `Ctrl` / `Alt` / `Shift` 或免按键）即可本地取词；针对中英混排、代码驼峰/下划线命名、桌面图标与高分屏做了优化，支持点击词头直接编辑重查、本地缓存与可选拼写纠错。
- **灵活的划词触发**：支持 4 种方式（图标 + 快捷键 / 仅「译」图标 / 仅快捷键 / 关闭），可单独用修饰键触发，支持防误触与应用黑名单。
- **多引擎对照 & 自定义 AI**：内置 Bing 词典、有道词典、Google / Bing 翻译、Free Dictionary、MyMemory、DeepL / DeepLX，也支持接入任意 OpenAI 兼容模型（DeepSeek、OpenAI、Gemini、Ollama 等）流式输出。每个服务都能单独开关、按词/句分流、拖拽排序与测速。
- **生词本、历史与刷词复习**：跨窗口同步 `★` 收藏与查词历史；内置卡片刷词（筛选、薄弱优先/乱序、正反向记忆、揭晓朗读、不熟词稍后重现），支持一键导出 **Anki (`.tsv`) / CSV / Markdown**。
- **日常细节**：PDF 去句中断行、代码标识符拆分、翻译后自动复制、跟随鼠标弹出、浅/深色/跟随系统主题、网络代理、在线/离线朗读切换，以及带签名和校验和验证的应用内更新。

---

## 安装与卸载

可在 [Releases](https://github.com/IOputting/HoverDict/releases) 手动下载压缩包，也可使用下面的命令行安装。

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
# 先退出 HoverDict，在安装目录或解压目录运行（默认仅预览，不直接删除）：
./uninstall.sh --dry-run
# 确认无误后执行卸载：
./uninstall.sh --apply
# 如需同时清除配置、历史、生词本、模型缓存和钥匙串中的 API Key，可加上：
# ./uninstall.sh --apply --purge-data --purge-credentials
```

> 若你是手动放到其他目录的，可用环境变量 `HOVERDICT_INSTALL_DIR` 指定实际安装路径；仅清理数据时不会删钥匙串凭据，仅清理凭据时也不会删配置文件里的内容。

<details>
<summary>Linux Wayland 与 macOS 权限说明</summary>

- **Linux Wayland**：GNOME Wayland 首次使用悬浮/截图 OCR 会弹出一次「共享屏幕」授权，勾选所有显示器后会记住授权，重启无需再点；若需在 Wayland 下使用修饰键悬停，可在托盘菜单点击「授权悬停取词权限」。窗口默认在有 `DISPLAY` 时走 XWayland 以保证跨屏定位稳定，静默截屏仍走 PipeWire Portal。
- **macOS**：首次运行请在 **系统设置 → 隐私与安全性** 中允许 **辅助功能** 与 **屏幕录制**。主程序支持 macOS 12.0+（ARM64 可选下载的 ONNX Runtime 需要 macOS 13.4+，更低版本建议直接用系统 Vision OCR；Intel 包暂未实机测试）。
- **macOS 划词与截图小贴士**：划词和双击优先通过辅助功能直接读取选区；少数不提供选区的应用可改用划词快捷键。处理敏感内容时建议配合应用黑名单使用。框选截图按 `Esc` 或右键取消。

</details>

---

## 使用小贴士

- **划词与悬停共用同一个修饰键**：比如都设为 `Ctrl` 时，**有选中文字会优先翻译选区**，没选中文字并停稳鼠标才会触发悬停取词。如果平时经常按 `Ctrl + C` 容易误触，可以在设置里稍微调长「最短按住时间」（例如划词 150 ms、悬停 500 ms）。等待期间按了其他键会自动取消。
- **公式或长截图识别**：如果某一行包含太多行内公式导致未能完整识别，程序会先保留原图并提示，这时可以缩小截图范围或切换到本地 **PP-OCRv6**。
- **临时展开或重试翻译**：本次查询会保持当前顺序并自动滚动到你刚点击的服务，下次查询恢复原设置。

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

- **本地优先、无账号、无遥测**：OCR 识别（系统原生 OCR 或本地 PP-OCRv6）、生词本、查词历史、配置与缓存均保存在本地。
- **什么时候会联网**：
  - 查词和翻译（可关闭在线服务，只用本地 Ollama）
  - 在线朗读（可在 **设置 → 常规** 切换为「仅本机离线语音」；仅启用本地服务时自动离线朗读）
  - 手动下载可选的 ONNX Runtime / PP-OCRv6 / 公式保护模型，以及开启拼写纠错或获取自定义 AI 站点图标时
  - 点击检查更新时（启动自动检查默认关闭，更新包经 Minisign Ed25519 + SHA-256 校验）
- **API Key 存储**：Windows 使用系统 DPAPI 加密；Linux / macOS 优先存入系统钥匙串（不可用时退回 `0600` 权限文件，并在设置页提示）。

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

- **[Pix2Text-MFD](https://huggingface.co/breezedeus/pix2text-mfd)**：提供可选的公式定位模型（软件本身不内置权重，需按需下载）。
- **[PaddleOCR / PP-OCRv6](https://github.com/PaddlePaddle/PaddleOCR)**（Apache-2.0）：提供可选按需下载的 PP-OCRv6 Tiny / Small ONNX 多语种文字检测与识别模型（来自 [PaddlePaddle Hugging Face](https://huggingface.co/PaddlePaddle) 官方仓库）。
- **[ONNX Runtime](https://github.com/microsoft/onnxruntime)**（MIT）与 **[ort](https://github.com/pykeio/ort)**（MIT / Apache-2.0）：提供可选动态加载的本地 CPU 推理运行库与 Rust 绑定。
- **[Slint](https://slint.dev/)**（GPL-3.0）：提供原生跨平台 GUI 界面框架。
- **[Tesseract OCR](https://github.com/tesseract-ocr/tesseract)**（Apache-2.0）：Linux 平台默认本地 OCR 引擎支持。

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

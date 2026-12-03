<div align="center">
  <img src="ui/app-icon.png" width="88" height="88" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p><b>极简、原生高性能的跨平台划词与悬浮 OCR 取词翻译工具</b></p>
  <p>基于 <b>Rust + Tauri v2</b> 构建 · 支持 <b>Linux (Wayland &amp; X11)</b> / <b>Windows</b> / <b>macOS</b></p>
  <p>
    <a href="https://github.com/IOputting/HoverDict/releases"><img src="https://img.shields.io/github/v/release/IOputting/HoverDict?color=2563eb&label=Release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-blue.svg" alt="License: GPL-3.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS-4b5563" alt="Platform" />
  </p>
</div>

---

## 🎬 功能演示

<table>
  <tr>
    <td width="50%" align="center">
      <b>悬浮 OCR 极速取词</b><br/>
      <sub>悬停单词自动识别（支持修饰键或无键纯悬停）</sub><br/><br/>
      <img src="docs/demo-hover.gif" alt="悬浮 OCR 取词演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>划词即译 · 多引擎对照</b><br/>
      <sub>选中文本贴边弹出矢量译标，一键多引擎翻译</sub><br/><br/>
      <img src="docs/demo-select.gif" alt="划词翻译演示" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <b>交互框选 OCR 截图翻译</b><br/>
      <sub>独立框选截屏，不打断录屏、不污染剪贴板</sub><br/><br/>
      <img src="docs/demo-ocr.gif" alt="OCR 截图翻译演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>自由拖动 &amp; 自适应窄屏布局</b><br/>
      <sub>任意拖动窗口、调整分隔条高度、支持多屏幕不同 DPI</sub><br/><br/>
      <img src="docs/demo-drag.gif" alt="窗口拖动与缩放演示" width="100%" />
    </td>
  </tr>
</table>

---

## 🎨 界面预览

<table>
  <tr>
    <td width="50%" align="center">
      <b>浅色模式</b><br/><br/>
      <img src="docs/theme-light.png" alt="浅色模式预览" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>深色模式</b><br/><br/>
      <img src="docs/theme-dark.png" alt="深色模式预览" width="100%" />
    </td>
  </tr>
</table>

<table>
  <tr>
    <td width="50%" align="center">
      <b>详尽单词释义与双语例句</b><br/><br/>
      <img src="docs/preview-word.png" alt="单词释义与双语例句" width="82%" />
    </td>
    <td width="50%" align="center">
      <b>长段落精准翻译</b><br/><br/>
      <img src="docs/preview-paragraph.png" alt="长段落翻译" width="82%" />
    </td>
  </tr>
</table>

<table>
  <tr>
    <td width="33%" align="center">
      <b>外观设置</b><br/><br/>
      <img src="docs/settings-appearance.png" alt="外观设置" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>翻译服务 &amp; 自定义 AI</b><br/><br/>
      <img src="docs/settings-services.png" alt="翻译服务设置" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>快捷键与取词</b><br/><br/>
      <img src="docs/settings-hotkeys.png" alt="快捷键与取词设置" width="100%" />
    </td>
  </tr>
</table>

---

## ✨ 核心特性

- **悬浮 OCR 取词**：
  - 鼠标静止悬停在屏幕任意单词上即可本地离线识别并弹出释义，支持**单独按住修饰键**（`Ctrl` / `Alt` / `Shift`，绝不误触 `Ctrl+C` 等组合键），也支持将触发键设为**「无」**实现纯悬停自动取词。
  - 智能处理复合标识符（如 `README.md`、`dismiss/crash`、`hover_lookup`），按光标位置精准切词。
- **贴边划词即译**：
  - 拖选文本或双击单词时，在光标旁立即弹出精致的矢量翻译图标，支持重复选词与高 DPI 多屏精准定位。
- **不打断录屏的离线 OCR 截图**：
  - 截图前自动隐藏翻译窗口；Windows 使用独立的多屏高 DPI 框选窗口（不拉起 `ms-screenclip:`），Linux GNOME Wayland 优先复用 PipeWire 静默帧进行框选，**录制屏幕时也可随时截图翻译且不污染剪贴板**。
  - **Windows / macOS 开箱即用**：直接调用系统原生 OCR（`Windows.Media.Ocr` / Apple Vision），无需额外安装 Tesseract（同时保留 Tesseract 作为可选回退）。
- **多翻译引擎 & 详尽词典详情**：
  - 内置免费免配置服务：**有道词典**、**Google 翻译**、**Bing 翻译**，并可选一键启用 **Bing 词典**、**Free Dictionary API**、**MyMemory 翻译**。
  - 原生支持非 OpenAI 标准的 **DeepL**（官方 Free `:fx` / Pro Key 及自建 DeepLX），同时支持添加任意 **OpenAI 兼容 AI 接口**（DeepSeek / OpenAI / Gemini / Ollama 等，支持 SSE 流式输出）。
  - 迷你翻译窗展示完整词典详情（音标发音、多词性多释义、词态变化、双语/英文例句），悬浮取词卡片则保持精简速览；服务列表支持**拖拽排序**。
- **极简交互 & 隐私友好**：
  - 窄屏自适应迷你窗（最小支持 `280px` 宽），顶部语言胶囊点击可展开/收起语种切换，支持置顶锁定、开机自启、静默启动。
  - 设置页所有更改**自动保存并即时生效**，自动检测快捷键冲突。
  - 智能朗读控制（点击朗读、再点停止，失焦或关闭窗口自动停止）。
  - 无遥测、无账号体系，配置与 API Key 仅存于本地，OCR 完全离线运行。

---

## ⌨️ 默认快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl + Alt + T` | 显示 / 隐藏翻译窗口 |
| `Ctrl + Alt + D` | 翻译当前选中文本 / 剪贴板 |
| `Ctrl + Alt + S` | 交互框选截图 OCR 翻译 |
| `Ctrl + Alt + Shift + S` | 静默截图 OCR 并自动复制 |
| 悬停 + `Ctrl`（或设为「无」） | 悬浮 OCR 极速取词 |

> 所有快捷键与触发方式均可在 **设置 → 快捷键与取词** 自由修改，改完自动保存并立即生效。

---

## 📦 下载与使用

前往 [Releases](https://github.com/IOputting/HoverDict/releases) 页面下载对应平台的预编译包：

### Windows（10 / 11）
1. Windows 10 / 11 已内置系统原生 OCR（`Windows.Media.Ocr`）与 WebView2，**开箱即用**，无需安装任何额外依赖（若系统未启用对应语言包，也可安装 [Tesseract-OCR](https://github.com/UB-Mannheim/tesseract/wiki) 作为回退）。
2. 解压 `HoverDict-windows-x86_64.zip`，双击运行 `hoverdict.exe`（常驻右下角系统托盘，右键托盘图标打开设置）。

### Linux（Ubuntu 24.04 Wayland / X11 / KDE / Sway / Hyprland）
1. 安装运行依赖（Ubuntu / Debian）：
   ```bash
   sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
   ```
2. 解压 `HoverDict-linux-x86_64.tar.gz`，运行 `./hoverdict` 即可。
3. 首次在 GNOME Wayland 使用悬浮取词时，系统会弹出一次「共享屏幕」确认框，授权后自动保存恢复令牌，后续永久静默取词（且 OCR 截图将自动复用该 PipeWire 画面，不打断系统录屏）。

### macOS（Apple Silicon / Intel）
1. macOS 已内置 Apple Vision 原生 OCR，**开箱即用**，无需额外安装 Tesseract（亦支持 `brew install tesseract tesseract-lang` 作为回退）。
2. 解压 `HoverDict-macos-arm64.tar.gz`（M 系列芯片）或 `HoverDict-macos-x86_64.tar.gz`（Intel），运行 `./hoverdict`。
3. 首次运行请在 **系统设置 → 隐私与安全性** 中勾选允许 HoverDict 使用 **辅助功能**（全局快捷键与划词）及 **屏幕录制**（悬浮与截图 OCR）。

---

## 🛠️ 从源码构建

### Linux
```bash
sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
  libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
./install.sh
```

### Windows / macOS
```bash
cd src-tauri
cargo build --release
```

### 自动构建（GitHub Actions）
仓库内置 [.github/workflows/build.yml](.github/workflows/build.yml)（完整兼容 SHA-256 Git 仓库），推送 `v*` 标签或在 Actions 页面点击 **Run workflow** 即可自动构建并发布 Linux / Windows / macOS 四端产物。

---

## 📄 许可证

本项目基于 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

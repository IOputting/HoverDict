<div align="center">
  <img src="ui/app-icon.png" width="88" height="88" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p>极简、原生高性能的跨平台划词与悬浮 OCR 取词翻译工具</p>
  <p>基于 <b>Rust + Tauri v2</b> 构建 · 支持 <b>Linux (Wayland &amp; X11)</b> / <b>Windows</b> / <b>macOS</b></p>
</div>

---

## ✨ 特性一览

- **极简轻量**：纯翻译专注设计，仅保留自适应迷你翻译窗与精简 3 栏设置页，常驻系统托盘，支持**置顶锁定**、**开机自启**与**静默启动**。
- **贴边划词即译**：拖选文本或双击单词时，在光标旁立即弹出「译」图标，空白处双击不误弹。
- **悬浮 OCR 取词**：鼠标静止悬停在屏幕任意单词上（支持单独按住 `Ctrl`/`Alt`/`Shift`，或设为「无」仅悬停自动触发，可自定义悬停时长，不误触 `Ctrl+C` 等组合键），通过本地静默截屏 + 离线 OCR（Windows 原生 `Windows.Media.Ocr` / macOS 原生 Apple Vision / Linux Tesseract）极速识别并可自动朗读。
- **多翻译引擎 & 拖拽排序**：
  - 开箱即用免配置服务：**有道词典**、**Google 翻译**、**Bing 翻译**。
  - 支持添加任意 **OpenAI 兼容 AI 接口**（DeepSeek / OpenAI / Gemini / Ollama 等，支持 SSE 流式输出与自动图标匹配）。
  - 服务列表支持**拖拽排序**，多引擎展示顺序与悬浮取词默认服务均严格按排序生效。
- **智能朗读控制**：点击朗读、再点停止，支持窗口失焦或关闭时自动停止朗读。
- **零侵入 & 隐私友好**：
  - Ubuntu GNOME Wayland 无需任何 GNOME Shell 扩展、无需注销重登。
  - 无遥测、无账号体系，配置与 API Key 仅存储在本地，OCR 完全离线运行。

---

## ⌨️ 默认快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl + Alt + T` | 显示 / 隐藏翻译窗口 |
| `Ctrl + Alt + D` | 翻译当前选中文本 / 剪贴板 |
| `Ctrl + Alt + S` | 交互框选截图 OCR 翻译 |
| `Ctrl + Alt + Shift + S` | 静默截图 OCR 并自动复制 |
| 悬停 + 单按 `Ctrl` | 悬浮 OCR 极速取词 |

> 所有快捷键均可在 **设置 → 快捷键与取词** 自由修改，保存时自动检测冲突并立即生效。

---

## 📦 下载与使用

前往 [Releases](https://github.com/IOputting/HoverDict/releases) 页面下载对应平台的预编译包：

### Linux（Ubuntu 24.04 Wayland / X11 / KDE / Sway / Hyprland）

1. 安装运行依赖（Ubuntu / Debian）：
   ```bash
   sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
   ```
2. 解压 `HoverDict-linux-x86_64.tar.gz`，运行 `./hoverdict` 即可。
3. 首次在 GNOME Wayland 使用悬浮取词时，系统会弹出一次「共享屏幕」确认框，授权后自动保存恢复令牌，后续永久静默取词。

### Windows（10 / 11）

1. Windows 10 / 11 已内置系统原生 OCR（`Windows.Media.Ocr`）与 WebView2，**开箱即用**，无需额外安装 Tesseract（若系统未启用对应语言包，也可安装 [Tesseract-OCR](https://github.com/UB-Mannheim/tesseract/wiki) 作为回退）。
2. 解压 `HoverDict-windows-x86_64.zip`，双击运行 `hoverdict.exe`（常驻右下角系统托盘，右键托盘图标打开设置）。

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

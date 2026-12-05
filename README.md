<div align="center">
  <img src="ui/app-icon.png" width="84" height="84" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p>一个轻量、简单的跨平台划词与悬浮 OCR 取词翻译小工具</p>
  <p>使用 <b>Rust + Tauri v2</b> 编写 · 支持 <b>Linux (Wayland &amp; X11)</b> / <b>Windows</b> / <b>macOS</b></p>
  <p>
    <a href="https://github.com/IOputting/HoverDict/releases"><img src="https://img.shields.io/github/v/release/IOputting/HoverDict?color=2563eb&label=Release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-blue.svg" alt="License: GPL-3.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS-4b5563" alt="Platform" />
  </p>
</div>

> 本意是想在Ubuntu上实现类似[Easydict](https://github.com/tisfeng/easydict)的鼠标悬停翻译、划词翻译等功能。后来ai神力，rust改写，干脆就适配了三个系统，目前测试了运行还不错的有Ubuntu24.04和Windows11。这段话应该是这个项目唯一我手敲的了吧 &

---

## 功能演示

<table>
  <tr>
    <td width="50%" align="center">
      <b>悬浮 OCR 取词</b><br/>
      <sub>鼠标悬停在单词上即可离线识别查词（支持修饰键或纯悬停）</sub><br/><br/>
      <img src="docs/demo-hover.gif" alt="悬浮 OCR 取词演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>划词弹窗 · 多引擎对照</b><br/>
      <sub>选中文本或双击单词后贴边弹出「译」图标，点击查看多引擎结果</sub><br/><br/>
      <img src="docs/demo-select.gif" alt="划词翻译演示" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <b>框选截图 OCR 翻译</b><br/>
      <sub>框选屏幕区域进行本地 OCR 识别并翻译，不覆盖剪贴板</sub><br/><br/>
      <img src="docs/demo-ocr.gif" alt="OCR 截图翻译演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>自由缩放 &amp; 窄屏自适应</b><br/>
      <sub>窗口支持任意拖动缩放、分隔条高度调节与多屏不同 DPI 适配</sub><br/><br/>
      <img src="docs/demo-drag.gif" alt="窗口拖动与缩放演示" width="100%" />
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
</table>

<table>
  <tr>
    <td width="50%" align="center">
      <b>单词释义与双语例句</b><br/><br/>
      <img src="docs/preview-word.png" alt="单词释义与双语例句" width="82%" />
    </td>
    <td width="50%" align="center">
      <b>段落翻译</b><br/><br/>
      <img src="docs/preview-paragraph.png" alt="长段落翻译" width="82%" />
    </td>
  </tr>
</table>

<table>
  <tr>
    <td width="33%" align="center">
      <b>外观与更新</b><br/><br/>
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

## 主要功能

- **悬浮 OCR 取词**：鼠标停在屏幕单词上即可通过本地 OCR 识别并弹出释义卡片。支持按住单个修饰键（`Ctrl` / `Alt` / `Shift`）触发，也可设为「无」实现纯悬停自动取词；针对 `README.md`、`hover_lookup` 等复合标识符会按光标位置尽量切分出当前单词。
- **划词与双击取词**：拖选或双击选中文字后，在光标旁弹出「译」图标，点击后展开完整翻译窗口；双击空白处未选中文字时不会误弹窗。
- **离线截图 OCR**：截图前自动隐藏自身窗口，框选区域离线识别文字（Windows 使用 `Windows.Media.Ocr`，macOS 使用 Apple Vision，Linux 使用 Tesseract 与 PipeWire / 系统截图），支持直接翻译或静默复制到剪贴板。
- **多翻译引擎 & 自定义 AI**：
  - 内置免配置服务：有道词典、Google 翻译、Bing 翻译（支持切换 `cn.bing.com` / `www.bing.com` 线路），另可按需启用 Bing 词典、Free Dictionary、MyMemory。
  - 支持配置 DeepL（官方 Key 或自建 DeepLX）以及任意 OpenAI 兼容接口（DeepSeek / OpenAI / Gemini / Ollama 等，支持流式输出）。
  - 服务顺序支持拖拽调整，提供词典音标朗读、词态变化与双语例句展示。
- **日常使用细节**：
  - 支持浅色 / 深色 / 跟随系统主题、网络代理配置（跟随系统 / 自定义 / 直连）、开机自启、静默启动、窗口置顶锁定。
  - 设置项自动保存并即时生效，内置**一键检查并更新**（从 GitHub Releases 自动下载替换当前版本）。
  - 无账号体系、无统计上报，配置与 API Key 仅保存在本地。

---

## 默认快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl + Alt + T` | 显示 / 隐藏翻译窗口 |
| `Ctrl + Alt + D` | 翻译当前选中文本 / 剪贴板 |
| `Ctrl + Alt + S` | 框选截图 OCR 翻译 |
| `Ctrl + Alt + Shift + S` | 静默截图 OCR 并复制 |
| 悬停 + `Ctrl`（或设为「无」） | 悬浮 OCR 取词 |

> 所有快捷键和触发方式均可在 **设置 → 快捷键与取词** 中按习惯修改。

---

## 安装与卸载

可以直接在 [Releases](https://github.com/IOputting/HoverDict/releases) 下载对应平台的预编译压缩包解压运行，也可以使用下面的一键脚本安装或彻底卸载（包含配置与缓存文件）。

### Windows（10 / 11）

Windows 10 / 11 已自带系统原生 OCR 与 WebView2，下载即可运行。

**一键安装最新版：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.ps1 | iex
```

**一键彻底卸载（删除应用、快捷方式、自启项、配置及缓存）：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.ps1 | iex
```

### Linux（Wayland / X11）

1. 先安装运行所需的系统工具（以 Ubuntu / Debian 为例）：
   ```bash
   sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
   ```
2. **一键安装最新版：**
   ```bash
   curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash
   ```
3. **一键彻底卸载（删除应用、桌面图标、快捷键、配置及缓存）：**
   ```bash
   curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
   ```

> GNOME Wayland 首次使用悬浮取词时会弹出一次「共享屏幕」授权提示，同意后会保存恢复令牌；如需在 Wayland 下使用修饰键悬停，可在托盘菜单点击「授权悬停取词权限」。

### macOS（Apple Silicon / Intel）

macOS 已自带 Apple Vision 原生 OCR，无需额外安装 Tesseract。

**一键安装最新版：**
```bash
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash
```

**一键彻底卸载（删除应用、自启项、配置及缓存）：**
```bash
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
```

> 首次运行请在 **系统设置 → 隐私与安全性** 中允许 HoverDict 使用 **辅助功能**（划词与全局快捷键）和 **屏幕录制**（悬浮与截图 OCR）。

### 应用内更新

打开 **设置 → 外观 → 软件更新**，点击 **一键更新** 即可自动检查 GitHub Releases；若已是最新版本会直接提示，有新版本则自动下载并替换当前位置的应用后重启。

---

## 从源码构建

如果你希望自行编译，确保已安装 Rust 工具链：

- **Linux** 需要先安装 GTK / WebKit / GStreamer 开发库：
  ```bash
  sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
    librsvg2-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
  ```
- 然后在任意平台执行：
  ```bash
  cd src-tauri
  cargo build --release
  ```

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

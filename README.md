<div align="center">
  <img src="ui/app-icon.png" width="84" height="84" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p>一个基于 <b>Rust + Tauri v2</b> 的桌面翻译小工具，支持悬浮 OCR 取词、划词翻译与原地覆盖译文</p>
  <p>尝试适配 Linux (Wayland / X11) · Windows · macOS（目前仅在 <b>Ubuntu 24.04</b> 与 <b>Windows 11</b> 试运行过）</p>
  <p>
    <a href="https://github.com/IOputting/HoverDict/releases"><img src="https://img.shields.io/github/v/release/IOputting/HoverDict?color=2563eb&label=Release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-blue.svg" alt="License: GPL-3.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS-4b5563" alt="Platform" />
  </p>
</div>

> 本意是想在Ubuntu上实现类似[Easydict](https://github.com/tisfeng/easydict)的鼠标悬停翻译、划词翻译等功能。后来ai神力，rust改写，干脆就适配了三个系统，目前测试了运行还不错的有Ubuntu24.04和Windows11。这段话应该是这个项目唯一我手敲的了吧 &

> **兼容说明**：本项目目前仅在 **Ubuntu 24.04（Wayland）** 和 **Windows 11** 上实际试运行过；macOS 以及其他 Linux 发行版 / 桌面环境虽已编写适配代码并提供构建产物，但暂未经过实机验证，使用中如有问题欢迎反馈。

---

## 功能演示

<div align="center">
  <b>框选 / 整页 OCR 原地覆盖翻译</b><br/>
  <sub>尝试按段落、分栏与列表切块识别，采样背景色在原文位置覆盖译文；按住 <code>Space</code> 或工具栏眼睛按钮可暂时隐去译文查看原文，松开恢复</sub><br/><br/>
  <img src="docs/demo-ocr.gif" alt="OCR 原地覆盖翻译演示" width="94%" />
</div>

<br/>

<table>
  <tr>
    <td width="50%" align="center">
      <b>鼠标悬浮 OCR 取词</b><br/>
      <sub>悬停在单词上本地识别并显示简短释义，支持移走自动隐藏与本地缓存</sub><br/><br/>
      <img src="docs/demo-hover.gif" alt="悬浮 OCR 取词演示" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>划词 / 双击原地贴片翻译</b><br/>
      <sub>选中文字后轻按 <code>Ctrl</code> 或点击「译」图标，原地覆盖或打开主窗</sub><br/><br/>
      <img src="docs/demo-select.gif" alt="划词原地翻译演示" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <b>主翻译窗 · 多引擎对照与例句</b><br/>
      <sub>支持词典 / 机翻 / AI 分流、按需展开、双击反查以及前进 / 后退历史记录</sub><br/><br/>
      <img src="docs/demo-drag.gif" alt="主翻译窗多引擎演示" width="44%" />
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
    <td width="50%" align="center">
      <b>常规与文本处理</b><br/><br/>
      <img src="docs/settings-appearance.png" alt="常规设置" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>翻译服务与自定义 AI</b><br/><br/>
      <img src="docs/settings-services.png" alt="翻译服务设置" width="100%" />
    </td>
  </tr>
  <tr>
    <td width="50%" align="center">
      <b>划词与悬浮取词设置</b><br/><br/>
      <img src="docs/settings-lookup.png" alt="取词设置" width="100%" />
    </td>
    <td width="50%" align="center">
      <b>全局快捷键设置</b><br/><br/>
      <img src="docs/settings-hotkeys.png" alt="快捷键设置" width="100%" />
    </td>
  </tr>
</table>

---

## 功能简介

HoverDict 使用 Rust + Tauri v2 和系统自带 WebView 构建，尽量保持轻量、无账号、无遥测，所有配置、缓存和 API Key 均仅保存在本地。

- **OCR 截图与划词原地覆盖翻译**
  - 框选屏幕区域后，尝试按段落、分栏、表格与列表项切块并发翻译，采样局部背景主色并按对比度配前景字色在原文位置覆盖显示；尝试根据块高自适应字号（兼顾标题与正文）、避免相邻译文块互相遮挡，并自动避让任务栏 / 顶栏 / 菜单栏；单个单词块会自动精简释义，鼠标悬停译文块可查看对应原文。
  - 覆盖层出现后，可按住 `Space`（空格）或右上角眼睛按钮暂时隐藏译文对照原文，松开即恢复；右上角工具栏平时隐去、移近浮现；支持复制、固定、转至主窗，右键 / `Esc` / 滚轮收起。
  - 划词与双击翻译也支持原地贴片模式。
- **本地离线悬浮 OCR 取词**
  - 鼠标悬停在单词上即可进行本地 OCR 识别并弹出释义小窗，可配置按住修饰键（`Ctrl` / `Alt` / `Shift`）或设为「无」直接悬停触发。
  - 针对暗色/彩色代码高亮、驼峰/下划线标识符与多屏高分缩放做了一些适配；支持靠近屏幕边缘自动避让光标、移走或按 `Esc` 及时中止识别与隐藏，以及长期保留单词释义的本地缓存。
  - 各平台使用不同的本地 OCR 方案：Windows 使用 `Windows.Media.Ocr`、macOS 使用 Apple Vision（结合 `NLTokenizer` 分词）、Linux 使用 Tesseract 配合 PipeWire 截屏（闲置 2 秒后释放录屏会话）。
- **划词与双击取词**
  - 提供 4 种触发方式（图标 + 快捷键 / 仅「译」图标 / 仅快捷键 / 关闭），支持将单个修饰键（默认 `Ctrl`）设为触发键，且可连续重复划选同一段文字。
- **多翻译引擎与自定义 AI**
  - 内置 Bing 词典、有道词典、Google 翻译、Bing 翻译（默认折叠按需展开），也可按需启用 Free Dictionary、MyMemory、DeepL（官方 Key / DeepLX）以及兼容 OpenAI 接口的模型（如 DeepSeek、OpenAI、Gemini、Ollama 等，支持流式输出与快速切词自动取消旧请求）。
  - 每个服务可单独设置启用状态、自动翻译与单词/句子分流，支持拖拽排序与连接测试。
- **日常辅助与稳定性细节**
  - 支持主窗内 `Ctrl+1..9` 复制对应译文并收起、`← / →`（或 `Alt + ← / →`）切换查词历史、双击译文或例句中的单词反查，以及窄窗口自动精简顶部工具栏。
  - 支持 PDF 去除句中断行、代码标识符拆分、翻译后自动复制、应用黑名单、跟随鼠标弹出、浅色/深色/跟随系统实时切换主题、代理配置、系统朗读、配置文件异常自动备份以及带 SHA-256 校验与失败回滚的应用内更新。

---

## 默认快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| `Ctrl + Alt + N` | 显示 / 隐藏主翻译窗口 |
| `Ctrl`（选中文字后轻按） | 划词与双击翻译 |
| `Ctrl + Shift + Z` | 框选截图 OCR 翻译（原地覆盖） |
| `Ctrl + Alt + Z` | 截图 OCR 并复制到剪贴板 |
| 悬停 + `Ctrl`（或设为「无」） | 鼠标悬浮 OCR 取词 |
| `Space`（按住，覆盖层显示时） | 暂时隐去译文与工具栏，查看原文 |
| `Ctrl + 1..9`（主翻译窗内） | 复制第 1..9 个译文并收起 |
| `← / →` 或 `Alt + ← / →`（主翻译窗内） | 切换上一条 / 下一条查词历史 |
| `Esc` | 收起主翻译窗 / 覆盖层 / 悬停窗 |

> 快捷键可在 **设置 → 快捷键** 中自行修改（录入期间会暂时停用全局快捷键与悬停取词）。

---

## 安装与卸载

> 提示：目前仅在 **Ubuntu 24.04（Wayland）** 与 **Windows 11** 上试运行过，其他系统环境请按需尝鲜。

可在 [Releases](https://github.com/IOputting/HoverDict/releases) 下载对应平台压缩包直接运行，也可使用下方脚本安装或卸载（卸载脚本会清理程序、配置与缓存）。

### Windows（已在 Windows 11 试运行）

Windows 10 / 11 通常已自带系统原生 OCR 与 WebView2。

**安装最新版：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.ps1 | iex
```

**卸载：**
```powershell
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.ps1 | iex
```

### Linux（已在 Ubuntu 24.04 Wayland 试运行）

1. 安装系统依赖（以 Ubuntu / Debian 为例）：
   ```bash
   sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv
   ```
2. **安装最新版：**
   ```bash
   curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash
   ```
3. **卸载：**
   ```bash
   curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
   ```

> GNOME Wayland 首次使用悬浮或截图 OCR 时会弹出一次「共享屏幕」授权提示，勾选显示器后会保存恢复令牌（重启一般无需重复授权）；若需在 Wayland 下使用修饰键悬停，可在托盘菜单点击「授权悬停取词权限」。

### macOS（暂未实机测试）

macOS 使用系统自带的 Apple Vision OCR，理论上无需额外安装 Tesseract。

**安装最新版：**
```bash
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash
```

**卸载：**
```bash
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
```

> 首次运行需要在 **系统设置 → 隐私与安全性** 中允许 HoverDict 使用 **辅助功能**（划词与全局快捷键）和 **屏幕录制**（悬浮与截图 OCR）。

### 应用内更新

在 **设置 → 网络与关于** 中点击 **检查更新**，可检测 GitHub Releases 并自动下载校验后替换重启。

---

## 从源码构建

需先安装 Rust 工具链：

- **Linux** 需安装 GTK / WebKit / GStreamer 开发库（以 Ubuntu / Debian 为例）：
  ```bash
  sudo apt install libgtk-3-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev \
    librsvg2-dev libgstreamer1.0-dev libgstreamer-plugins-base1.0-dev
  ```
- 编译：
  ```bash
  cd src-tauri
  cargo build --release
  ```

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

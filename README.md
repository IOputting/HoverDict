<div align="center">
  <img src="crates/hoverdict-ui-slint/ui/icons/app-icon.png" width="84" height="84" alt="HoverDict" />
  <h1>HoverDict</h1>
  <p>基于 <b>Rust + Slint 原生 GUI</b> 的轻量桌面翻译与生词复习工具（实验性分支 <code>Great_alchemy</code>）<br/>支持悬浮 OCR 取词 · 划词/截图原地覆盖翻译 · 多引擎对照 · 生词本与刷词复习</p>
  <p>
    <a href="https://github.com/IOputting/HoverDict/releases"><img src="https://img.shields.io/github/v/release/IOputting/HoverDict?color=2563eb&label=Release" alt="Release" /></a>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0-blue.svg" alt="License: GPL-3.0" /></a>
    <img src="https://img.shields.io/badge/Platform-Linux%20%7C%20Windows%20%7C%20macOS%20(Experimental)-4b5563" alt="Platform" />
  </p>
</div>

> 本意是想在Ubuntu上实现类似[Easydict](https://github.com/tisfeng/easydict)的鼠标悬停翻译、划词翻译等功能。后来ai神力，rust改写，干脆就适配了三个系统，目前测试了运行还不错的有Ubuntu24.04和Windows11。这段话应该是这个项目唯一我手敲的了吧 &

> 现在逐渐不知道自己在干什么了，虽然本来也不知道吧，但至少知道大概脉络(应该) 。然而昨天ai review的:"**低级钩子 `down_vks` 漏掉 `WM_KEYUP` 后永久卡死**,**划完词马上按 `Ctrl` 的竞态 + `allow_copy_fallback = false`**..." 我是真的不知道在干什么了 钩子 竞态。 嗯，反正能用就行/ 有机会看看这些东西是什么吧。

> **兼容说明**：本项目目前仅在 **Ubuntu 24.04（Wayland）** 与 **Windows 11** 上实际试运行过；macOS 及其他 Linux 发行版 / 桌面环境已编写适配代码并提供构建产物，但暂未经过实机验证，使用中如有问题欢迎提 Issue 反馈。

---

## 核心亮点

- **全场景原地覆盖翻译**：不止浏览器网页，**PDF 文档、英文软件界面/设置面板、电子书、图片、终端或游戏画面**均可框选（或划词）按段落/分栏切块识别，采样真实底色在原文位置直接覆盖译文；按住 `Space` 即可透视对照原文。
- **本地离线悬浮 OCR 取词**：鼠标停在单词上（可配 `Ctrl` / `Alt` / `Shift` 或免修饰键）即可本地取词并弹出卡片；支持中英混排拆分、桌面图标识别、点击词头就地修改重查，以及可选多源拼写纠错。
- **多引擎对照 & 自定义 AI**：内置 Bing / 有道词典、Google / Bing 翻译、Free Dictionary、MyMemory、DeepL / DeepLX，并支持接入任意 OpenAI 兼容模型（DeepSeek、OpenAI、Gemini、Ollama 等）流式输出。
- **生词本、查词历史与刷词复习**：悬停卡片与主窗一键 `★` 收藏生词，跨窗口实时同步；内置卡片刷词模式（揭晓自动朗读、正反向记忆、短间隔巩固不熟词），支持一键导出 **Anki (`.tsv`) / CSV / Markdown**。
- **轻量原生界面、无账号、无遥测**：采用纯 Rust + Slint 原生界面，Windows 11 单文件约 **14.9 MB**，待机内存约 **4–6 MB**、活跃使用约 **26 MB**、待机接近 0% CPU；所有配置、生词本与查词历史仅存本地；API Key 在 Windows 端使用 Win32 DPAPI 加密落盘，在 Linux / macOS 端优先存入系统钥匙串（Secret Service / Keychain，无可用钥匙串时自动回退为 `0600` 权限未加密存储并在设置页标明）。

---

## 体积与资源占用（Windows 11 实测）

<sub>以下为 Windows 11 下的本地实测截图，具体占用会随系统环境、启用服务数量与使用场景有所波动。</sub>

<table>
  <tr>
    <td width="34%" align="center">
      <b>单文件体积（14.9 MB）</b><br/><br/>
      <img src="docs/perf-binary-size.png" alt="Windows 单文件体积 14.9 MB" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>后台待机（4.7 MB · 0% CPU）</b><br/><br/>
      <img src="docs/perf-idle-ram.png" alt="后台待机内存 4.7 MB" width="100%" />
    </td>
    <td width="33%" align="center">
      <b>打开窗口活跃查词（26.3 MB）</b><br/><br/>
      <img src="docs/perf-active-ram.png" alt="活跃查词内存 26.3 MB" width="100%" />
    </td>
  </tr>
</table>

---

## 功能演示

<div align="center">
  <b>框选 / 整页 OCR 原地覆盖翻译</b><br/>
  <sub>支持浏览器网页、PDF、英文软件设置面板、电子书、图片等任意屏幕画面；按段落、分栏与列表切块并发翻译，采样局部背景色覆盖原文，按住 <code>Space</code> 或眼睛按钮可临时透视原文</sub><br/><br/>
  <img src="docs/demo-ocr.gif" alt="OCR 原地覆盖翻译演示" width="94%" />
</div>

<br/>

<table>
  <tr>
    <td width="50%" align="center">
      <b>鼠标悬浮 OCR 取词</b><br/>
      <sub>本地静默识别并弹出释义卡片，支持点击词头修改重查与一键 <code>★</code> 收藏</sub><br/><br/>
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
      <sub>词典 / 机翻 / AI 分流、按需展开、双击反查以及持久化历史记录导航</sub><br/><br/>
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
      <b>生词本与查词历史</b><br/><br/>
      <img src="docs/settings-vocab.png" alt="生词本与查词历史" width="100%" />
    </td>
  </tr>
  <tr>
    <td colspan="2" align="center">
      <b>全局快捷键设置</b><br/><br/>
      <img src="docs/settings-hotkeys.png" alt="快捷键设置" width="60%" />
    </td>
  </tr>
</table>

---

## 功能详解

### 1. OCR 截图与划词原地覆盖翻译
- 不限应用类型——网页、**PDF 论文/文档、全英文软件与系统设置界面、图片、电子书、游戏字幕**等任意屏幕区域均可框选识别，按段落、分栏、表格与列表项切块并发翻译，自动采样局部背景主色并按对比度匹配字色；支持多显示器（含副屏负坐标）精确定位与任务栏/顶栏避让。
- 划词贴片模式采样背景时自动避开系统蓝色选区高亮，覆盖更自然。
- 覆盖层出现后可按住 `Space` 或右上角眼睛按钮透视原文，松开恢复；支持复制、固定、转至主窗，右键 / `Esc` / 滚轮收起。

### 2. 本地离线悬浮 OCR 取词
- 支持配置触发修饰键（`Ctrl` / `Alt` / `Shift`）或「无（纯悬停）」，并支持移走自动隐藏与本地单词/音频持久缓存。
- 针对中英混排、代码高亮、驼峰/下划线标识符、浅色壁纸桌面图标及高分屏缩放做了专项优化。
- 悬停卡片支持点击词头直接编辑并回车重查；可在设置中开启试验性**多源拼写纠错**（查无释义时并发请求有道 / Datamuse / Bing 建议并在编辑距离 ≤ 2 内自动重试）。
- 各平台本地引擎：Windows 使用 `Windows.Media.Ocr`（结合 UIA 辅助读取），macOS 使用 Apple Vision（结合 `NLTokenizer`），Linux 使用 Tesseract + PipeWire 静默截屏（闲置自动释放录屏会话）。

### 3. 划词与双击取词
- 提供 4 种触发方式（图标 + 快捷键 / 仅「译」图标 / 仅快捷键 / 关闭），支持将单个修饰键（默认 `Ctrl`）设为触发键，并屏蔽 `Ctrl+C/V/A` 等组合键误触发。
- 支持应用黑名单（前台命中时自动暂停划词与悬停取词）。

### 4. 多翻译引擎与自定义 AI
- 内置 Bing 词典、有道词典、Google 翻译、Bing 翻译（默认折叠按需展开），可选启用 Free Dictionary、MyMemory、DeepL（官方 Key / DeepLX）与任意 OpenAI 兼容接口（支持自定义 Prompt、流式输出与切词自动取消旧请求）。
- 每个服务均可独立配置启用状态、自动翻译与词/句分流，支持拖拽排序、图标获取与一键测速。

### 5. 生词本、历史记录与刷词复习
- 悬停卡片与主翻译窗均支持一键 `★` 收藏/取消，并与设置页实时跨窗口同步；查词历史本地持久化（重启保留）。
- **刷词复习**：支持筛选「全部生词 / 未熟练（<3次）」、排序「薄弱优先 / 随机乱序」、模式「看词想义 / 看义想词」；按 `Space` 或点击卡片揭晓并自动朗读，标记「不熟」会短间隔插回队列强化记忆，本轮结束后可一键重刷不熟词。
- 支持将生词本一键导出为 **Anki (`.tsv`)**、**CSV**、**Markdown** 并自动复制到剪贴板。

### 6. 日常效率与稳定性
- 支持 PDF 去除句中断行、代码标识符拆分、翻译后自动复制、跟随鼠标弹出、浅色/深色/跟随系统实时主题切换、网络代理、系统朗读、配置文件异常备份，以及带 **Minisign Ed25519 签名验证** + SHA-256 校验与失败回滚的应用内一键更新（启动时静默自动更新默认关闭，可在设置中按需开启）。

### 7. 网络请求、隐私与平台说明
- **完全本地的功能**：屏幕 OCR 识别、生词本、查词历史、配置与缓存均在本地完成，无账号系统、无埋点遥测。
- **会发起外部网络请求的场景**：
  - 查词与翻译：默认启用 Bing 词典、有道词典与 Google 翻译（Bing 翻译默认折叠按需展开）；也可在设置中关闭在线服务，仅使用本地 Ollama。
  - 试验性「多源拼写纠错」（默认关闭）：手动开启后，英文悬停查无释义时会并发向有道 / Datamuse / Bing 建议接口查询拼写建议。
  - 自定义 AI 服务图标获取：添加自定义接口或点击「获取图标」时，会先尝试目标站点 `favicon`，失败后回退至 DuckDuckGo / Google Favicon 服务（会携带目标接口域名）。
  - 检查更新：向 GitHub Releases 查询最新版本并下载发布包与签名文件。
- **Linux Wayland 说明**：在检测到 `DISPLAY`（XWayland）的 Wayland 桌面环境下，窗口层默认设置 `WINIT_UNIX_BACKEND=x11` 通过 XWayland 运行以保证跨屏绝对坐标与弹窗置顶稳定；静默截屏仍通过原生 Wayland PipeWire Portal 完成，系统托盘采用纯 Rust `ksni`（D-Bus StatusNotifierItem）。
- **API Key 落盘保护**：Windows 使用 DPAPI 加密（账户迁移等导致无法解密时会保留原密文、界面提示并支持一键清除）；Linux 使用 Secret Service（GNOME Keyring / KWallet）、macOS 使用 Keychain，并在检测到系统钥匙串不可用时回退至 `0600` 明文且在设置页提示。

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
| 主翻译窗 | `Ctrl + 1..9` | 复制第 1..9 个译文并收起 |
| 主翻译窗 | `← / →` 或 `Alt + ← / →` | 切换上一条 / 下一条查词历史 |
| 刷词复习 | `Space` / `R` / `S` | 揭晓并朗读（再按重听）/ 重听 / 跳过 |
| 刷词复习 | `1` 或 `←` / `2` 或 `→` 或 `Enter` | 不熟（稍后重来）/ 记住了（复习次数 +1） |
| 通用 | `Esc` | 收起主翻译窗 / 覆盖层 / 悬停窗 |

> 全局快捷键可在 **设置 → 快捷键** 中自定义（录入期间自动暂停全局热键与悬停取词）。

---

## 安装与卸载

可在 [Releases](https://github.com/IOputting/HoverDict/releases) 下载对应平台压缩包直接运行，也可使用下方脚本一键安装或卸载（卸载脚本会清理程序、配置与缓存）。

### Windows（已在 Windows 11 试运行）

Windows 10 / 11 开箱即用，自带原生 OCR，单文件直接运行。

```powershell
# 安装最新版
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.ps1 | iex

# 卸载
irm https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.ps1 | iex
```

### Linux（已在 Ubuntu 24.04 Wayland 试运行）

```bash
# 1. 安装系统依赖（Ubuntu / Debian 示例）
sudo apt install tesseract-ocr tesseract-ocr-chi-sim tesseract-ocr-eng wl-clipboard mpv

# 2. 安装最新版
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash

# 卸载
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
```

> GNOME Wayland 首次使用悬浮或截图 OCR 时会弹出一次「共享屏幕」授权提示，勾选所有显示器后会保存恢复令牌（重启无需重复授权）；若需在 Wayland 下使用修饰键悬停，可在托盘菜单点击「授权悬停取词权限」。

### macOS（Experimental · 暂未实机测试）

macOS 使用系统自带 Apple Vision OCR，无需额外安装 Tesseract。

```bash
# 安装最新版
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/install.sh | bash

# 卸载
curl -fsSL https://raw.githubusercontent.com/IOputting/HoverDict/main/scripts/uninstall.sh | bash
```

> 首次运行需在 **系统设置 → 隐私与安全性** 中允许 HoverDict 使用 **辅助功能**（划词与全局快捷键）和 **屏幕录制**（悬浮与截图 OCR）。
>
> 若未通过上述 `install.sh` 脚本，而是从浏览器手动下载 `.tar.gz` 解压运行，因未购买 Apple 开发者证书签名，macOS Gatekeeper 可能会拦截启动，执行一次解除隔离即可：`xattr -cr /path/to/HoverDict`（或对 `hoverdict` 二进制执行 `xattr -cr hoverdict`）。

### 应用内更新

在 **设置 → 网络与关于** 中点击 **检查更新**，支持检测 GitHub Releases 并自动下载、**Minisign Ed25519 签名验证** + SHA-256 校验与替换重启（「启动时自动检查并静默更新」默认关闭，可按需开启）。

> **签名过渡说明**：Minisign 签名验证从包含该功能的版本起生效；`v0.1.50` 及更早版本客户端不含验签逻辑，建议手动升级至带签名验证的版本后再使用应用内自动更新。

---

## 从源码构建

项目采用三 Crate Cargo 工作区架构：
- `crates/hoverdict-core`：纯 Rust 核心翻译引擎、平台钩子、OCR、生词本与业务流（零 GUI 依赖）
- `crates/hoverdict-ui-slint`：Slint 原生界面与跨平台窗口宿主（`winit` + `renderer-software`）
- `crates/hoverdict-app`：可执行程序入口、系统托盘（Windows/macOS `tray-icon`，Linux `ksni`）与本地 IPC

需先安装 Rust 工具链：

- **Linux** 需安装基础字体、输入法、D-Bus 与 GStreamer 开发库（Ubuntu / Debian 示例）：
  ```bash
  sudo apt install libunwind-dev libdbus-1-dev pkg-config libfontconfig1-dev \
    libxkbcommon-dev libx11-dev libwayland-dev libgstreamer1.0-dev \
    libgstreamer-plugins-base1.0-dev
  ```
- 编译、静态检查与单元测试：
  ```bash
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --release -p hoverdict
  ```
  > 单元测试覆盖三平台共享的输入状态机（修饰键防误触、漏键清理、划词后轻按修饰键竞态）、IPC 并发回环、划词读取策略、中英文反查分词与 OCR 文本/选词逻辑；操作系统级钩子超时等底层交互仍需实机验证。

---

## 许可证

本项目采用 [GNU General Public License v3.0 (GPL-3.0)](LICENSE) 开源。

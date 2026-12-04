<div align="center">

<img src="assets/icon.png" width="96" alt="ThunderMD">

# ThunderMD

**Windows 原生桌面 Markdown 编辑器 · Rust + egui**

启动快 · 体积小 · 中文排版友好

</div>

---

## ✨ 简介

ThunderMD 是一款面向 Windows 的原生桌面 Markdown 编辑器，使用 Rust（2024 edition）编写，基于 [eframe / egui](https://github.com/emilk/egui) 即时模式 GUI，并采用 OpenGL（glow）后端渲染，Markdown 解析由 [pulldown-cmark](https://github.com/pulldown-cmark/pulldown-cmark) 完成。

- **启动快**：选用 glow 而非 wgpu 后端，冷启动更快；开发构建也会对依赖做优化，调试时界面不卡顿。
- **体积小**：发布版开启 `lto = "fat"`、`codegen-units = 1`、`panic = "unwind"`、`strip = true`（保留崩溃捕捉与 `crash.log` 堆栈诊断），并静态链接 VC++ 运行库，产物为单个免安装 exe，零外部 DLL 依赖，运行时不弹出控制台窗口。
- **中文友好**：中文连续行软换行时不额外插入空格、英文行间自动补空格；字体扫描与中英混排度量单独处理，默认字体组合为 Segoe UI / Consolas + 微软雅黑。

## 📦 下载使用（免安装绿色版）

前往 [GitHub Releases](https://github.com/czh26/ThunderMD/releases) 页面下载最新版本的 `ThunderMD-v*-windows-x86_64.zip` 压缩包，解压到任意目录后直接双击 `ThunderMd.exe` 即可运行：

- **运行环境**：Windows 10 / Windows 11（64 位 `x86_64`）
- **免安装零依赖**：程序已静态链接 MSVC / VC++ 运行库，无需安装 Visual C++ Redistributable 或任何额外组件
- **完整性校验（可选）**：Release 附件中同时提供同名 `.zip.sha256` 校验文件，可在 PowerShell 中运行 `Get-FileHash .\ThunderMD-v0.1.0-windows-x86_64.zip -Algorithm SHA256` 核对

> [!NOTE]
> **Windows SmartScreen 首次运行提示**：由于个人开源项目暂未附加商业代码签名证书，首次运行 `ThunderMd.exe` 时若遇系统弹出「Windows 已保护你的电脑」拦截提示，请点击 **「更多信息」** → **「仍要运行」** 即可正常启动。

## 🚀 功能特性

### 编辑与预览

- **三种视图与双向同步滚动**：编辑、分屏（默认）、预览，可随时切换；分屏模式下编辑区与预览区按块级位置双向同步滚动，另有**源代码模式**切换。
- **命令面板与快速跳转**：`Ctrl+Shift+P` 打开命令面板（支持中英文别名、首拼及快捷键检索，最近命令优先），`Ctrl+P` 快速打开工作区/最近文件，`Ctrl+G` 跳转到指定行号或 `行:列`。
- 编辑区内置轻量 **Markdown 语法高亮**（含 math、HTML 混合块、超长行按需裁剪），行尾两个空格的硬换行以淡色 `·` 标出。
- **Markdown 快捷格式化**：支持粗体、斜体、删除线、高亮、行内代码包裹/切换，一至六级标题与升降级，引用、无序/有序/任务列表切换，智能识别剪贴板 URL 插入链接/图片，以及弹窗自定义行列数插入 GFM 表格；跨围栏代码块的多行选区会自动跳过围栏内部与边界，所有格式化操作均支持 `Ctrl+Z` 一步撤销。
- **列表与围栏智能编辑**：在无序、有序、任务列表或引用行按 `Enter` 自动续写前缀（有序编号自动递增，空项逐级退缩进或退出列表）；列表行或多行选区按 `Tab` / `Shift+Tab` 整体缩进或反缩进；代码围栏未闭合时按 `Enter` 自动补全闭合围栏。
- **自动闭合**括号、引号与代码围栏，可单独设置是否在代码块内生效。
- **查找与替换**：支持区分大小写、全词匹配和正则表达式，预览模式下也支持查找跳转与当前命中块高亮。
- **多编码与大文件支持**：自动识别 UTF-8（含 BOM）、UTF-16 LE/BE、GBK/GB18030、Big5 等编码与 LF/CRLF 换行符，支持从状态栏一键切换；大于 2 MB 文件后台异步加载，大于 20 MB 文件先弹出确认，遇到异常字节时提供只读无损 UTF-8 回退。
- **崩溃保护与外部变更监测**：编辑过程中按节流将未保存草稿、光标和滚动位置快照至 `.backups`，异常退出重开时弹出恢复面板；后台监测已打开文件的磁盘修改/删除并在保存前防范覆盖冲突。
- **任务列表可交互**：在预览中点击复选框会同步回写源码。
- **字数统计**：支持选区统计，可选择排除代码块 / 行内代码、忽略 Markdown 标记符号。
- **剪贴板增强**：纯文本粘贴；粘贴网页 / 富文本时可自动转为 Markdown（默认关闭）；粘贴剪贴板图片时自动保存为 PNG 到文档同级的 `assets/` 目录并插入图片链接（未保存的新文档暂存于临时目录，首次保存时自动迁移并回写链接）。
- 关闭标签或退出时，如有未保存的修改会弹窗确认。

### 多文档管理

- **闪电启动台欢迎主页**：空会话或主动打开「欢迎主页」时展示居中聚光灯启动台，提供 2×2 核心快捷入口（新建空白文档、打开本地文件、打开工作目录、内置语法说明书，自动同步当前快捷键键帽）、首次冷启动示例文档一键生成引导与文件拖放提示条。
- **最近文档持久化与置顶**：自动持久化记录最近打开或保存的文档（展示中文相对打开时间），支持一键**置顶 / 取消置顶**常用文档（置顶项优先排列且不被自动淘汰）、在资源管理器中定位、复制完整路径、移除单条记录及一键清空未置顶列表。
- **多标签页**：支持拖拽重排、右键菜单、同名文件自动消歧，可重新打开刚关闭的标签。
- **会话恢复**：启动时可恢复上次打开的标签（可在设置中关闭）。
- **侧边栏**，包含四个面板：
  - 📁 **文件树**：打开文件夹作为工作区，懒加载目录、自然排序（`2.md` < `10.md`），支持新建文件 / 文件夹、行内重命名、移入回收站，并监听文件变化；
  - 📰 **文章列表**：后台扫描工作区内的 Markdown 文件，提取标题（Front Matter `title` → 首个 H1 → 文件名）与摘要；
  - 🧭 **大纲**：由当前文档标题生成，支持折叠与当前章节高亮，点击跳转；
  - 🔎 **全局搜索**：后台增量检索工作区内 Markdown 文件（并优先包含已修改未保存标签的当前内存内容），支持区分大小写、全词与正则表达式，点击结果一键打开文件并定位至目标行与列。
- 支持将文件拖入窗口打开，也支持通过命令行参数打开：`ThunderMd.exe a.md b.md`。
- **单窗口模式（默认开启）**：已有窗口运行时，双击 `.md` 文件或从命令行再次启动会自动在当前窗口以新标签打开并前置恢复窗口（已打开的文件直接切换到对应标签）；也可在设置中关闭以恢复每次新开窗口。

### 语法支持

在 CommonMark 基础上支持 GFM、脚注、上下标、Front Matter，并提供若干 ThunderMD 扩展语法。完整清单见内置语法说明书（数据源：[`src/manual.md`](src/manual.md)）。

| 类别 | 支持内容 |
|---|---|
| 标题 | ATX 标题（`#` ~ `######`）、Setext 下划线式标题、自定义锚点 `{#id}` ¹ |
| 段落与换行 | 段落、软换行、行尾两个空格 / 反斜杠 `\` 硬换行、`<br>` |
| 文字样式 | 粗体、斜体、粗斜体、删除线 `~~`、高亮 `==文字==` ¹、上标 `^x^` / 下标 `~x~` ¹ ²、`<u>` / `<ins>` 下划线 |
| 列表 | 无序、有序、指定起始编号、多级嵌套、列表项内段落与代码块、任务列表 |
| 引用与提示块 | 普通 / 嵌套引用，GFM 提示块 `[!NOTE]` `[!TIP]` `[!IMPORTANT]` `[!WARNING]` `[!CAUTION]` |
| 代码 | 行内代码（含双反引号）、反引号 / 波浪线围栏代码块、缩进代码块；围栏代码块支持语法高亮、行号与一键复制 |
| 链接 | 行内、带标题、引用式、尖括号自动链接、裸网址自动识别、文内锚点、`mailto:` 邮箱链接 |
| 图片 | 行内 / 带标题 / 引用式图片、本地相对路径、`<img width height>` 指定尺寸、可点击图片链接；支持本地与网络图片（PNG、JPEG、GIF、WebP、BMP） |
| 表格 | GFM 表格、列对齐、单元格内行内格式、`\\|` 转义竖线、HTML 混合 `<table>` 表格 |
| 公式与图表 | 行内数学公式 `$...$` / 块级公式 `$$...$$` ¹ ²、`mermaid` 流程图/时序图/甘特图卡片（导出时按需注入 KaTeX / Mermaid 渲染脚本） |
| 脚注与目录 | 数字 / 命名脚注（点击可跳转与返回）、`[TOC]` / `[[TOC]]` / `[[_TOC_]]` 自动目录 ¹ |
| 分割线与 Emoji | `---` / `***` / `___` 分割线、`:emoji:` 短码 ¹ |
| 元数据 | YAML（`---`）与 TOML（`+++`）Front Matter ² |
| 内嵌 HTML | `<kbd>`、`<mark>`、`<sup>` / `<sub>`、`<span style>`、`<font>`、`<center>`、`<p align>` / `<div align>`、`<details>` / `<summary>`、`<b>` `<i>` `<s>` `<del>` `<code>` `<a>`、HTML 注释 |
| 音视频 | `<video>` / `<audio>` 媒体卡片；图片语法中写音视频链接自动升级为卡片 ¹；本地 mp4 / mov / m4a / wav / flac 可读取时长 |
| 转义 | 反斜杠转义、HTML 字符实体 |

¹ ThunderMD 扩展语法，其他编辑器可能不支持。
² 受设置项控制：上标 / 下标默认关闭，Front Matter 显示与数学公式渲染默认开启。

围栏代码块语法高亮支持的语言标识符：`c` / `cpp` / `h` / `hpp`、`js` / `jsx` / `mjs`、`ts` / `tsx`、`py` / `python`、`rs` / `rust`、`json` / `jsonc` / `json5`、`bash` / `sh` / `shell` / `zsh`、`sql`、`toml`、`yaml` / `yml`、`go` / `golang`、`java`、`cs` / `csharp`、`kt` / `kotlin`、`swift`、`php`、`html` / `xml` / `svg`、`css` / `scss` / `less`、`powershell` / `ps1` / `pwsh`、`dockerfile` / `docker`、`diff` / `patch`、`md` / `markdown`（以及完整语法列表中的所有扩展语言与别名）。

> [!TIP]
> 按 <kbd>F1</kbd> 打开内置**语法说明书**：按分类浏览所有语法卡片，支持中英文关键词搜索、实时预览、一键复制与插入当前文档，相关卡片上还可直接切换对应设置项。

> [!WARNING]
> 开启「上标 / 下标」后，成对的单个 `~` 会被解析为下标而不再表示删除线。删除线请始终使用 `~~文字~~`。

### 导入与导出

- **导出 HTML / HTML 片段**：导出带主题样式的完整单文件文档（或仅正文片段），可选择将本地图片以 Base64 内嵌，并仅在文档包含数学公式或 Mermaid 时按需注入 KaTeX / Mermaid 渲染脚本（文档不含公式/图表时零外部脚本依赖，公式亦可切换为源码直出）；文档标题优先读取 Front Matter 中的 `title`。
- **导出 PDF… / 打印…**：调用本机 Microsoft Edge（`msedge.exe`）以无头模式直接生成印刷排版 PDF，或通过系统默认浏览器打开打印页面另存为 PDF；支持自动强制浅色打印配色、表格与代码块分页控制、数学公式与 Mermaid 矢量渲染。
- **导入 HTML**：按 BOM → `<meta charset>` → UTF-8 → GBK 的顺序识别编码，优先提取 `<article>` / `<main>` 正文并转换为 Markdown，同时换算相对路径。
- **复制为 HTML / 复制为 Markdown**：便于粘贴到邮件、富文本编辑器等场景。
- 导入、导出 PDF 与导出 HTML 均在后台异步执行，顶部浮层状态条实时展示进度并支持随时取消大文件/PDF 任务。

### 外观与个性化

内置 5 套主题，支持日 / 夜一键热切换，日间、夜间各自使用的主题可在设置中指定：

| 编号 | 名称 | 英文名 | 色调 | 说明 |
|---|---|---|---|---|
| 01 | 无界疾风 | Zen Horizon | 浅色 | 默认主题，默认日间主题 |
| 02 | 白昼疾影 | Scarlet Streak | 浅色 | 可设为日间主题 |
| 03 | 半山书房 | Atelier Contrast | 撞色 | 可设为日间主题 |
| 04 | 黑金疾电 | Carbon & Gold | 深色 | 默认夜间主题 |
| 05 | 钛晶流光 | Titanium Glass | 深色 | 可设为夜间主题 |

「外观与编辑器设置」中还可调整：

- **字体**：后台扫描系统字体，分别设置预览正文、编辑器、代码块字体（代码块优先列出等宽字体），支持按名称筛选；
- **排版与缩放**：编辑器 / 预览字号（10–32 pt）、预览行高（1.2–2.2）、预览段距（0.3–1.5 em）、界面缩放（75%–200%），以及可选的最大行宽限制（560–1400 px，居中显示）；
- **Markdown 与编辑器**：上标 / 下标、Front Matter 显示、代码块行号、自动闭合、富文本粘贴转换、启动恢复标签、单窗口模式（双击文件在已有窗口打开）；
- **字数统计**：排除代码、忽略标记符号；
- **文件关联**：在设置面板或「设置」菜单中一键「设为默认 Markdown 编辑器」（仅写入当前用户 `HKCU` 注册表，无需管理员权限，支持 `.md` / `.markdown` / `.mdown` / `.mkd` 并自动修复便携版移动后的 exe 路径），引导前往 Windows 默认应用设置页确认，也支持随时「取消关联」；
- **窗口**：默认使用自绘无边框窗口，也可改用 Windows 系统原生标题栏（重启后生效）。

**快捷键可自定义**：快捷键设置窗口支持搜索、分组浏览、按键录制、冲突检测，以及以 JSON 格式导入 / 导出自定义配置。

## ⌨️ 常用快捷键

以下为默认快捷键，均可在快捷键设置（<kbd>Ctrl</kbd>+<kbd>K</kbd>）中修改或解绑。

| 功能 | 快捷键 | 功能 | 快捷键 |
|---|---|---|---|
| 新建文档 | `Ctrl+N` | 新建标签页 | `Ctrl+T` |
| 打开文件 | `Ctrl+O` | 快速打开文件 | `Ctrl+P` |
| 打开文件夹 | `Ctrl+Shift+O` | 命令面板 | `Ctrl+Shift+P` |
| 保存 | `Ctrl+S` | 另存为 | `Ctrl+Shift+S` |
| 关闭标签页 | `Ctrl+W` | 重新打开关闭的标签 | `Ctrl+Shift+T` |
| 下一个 / 上一个标签页 | `Ctrl+Tab` / `Ctrl+Shift+Tab` | 退出 | `Ctrl+Q` |
| 编辑 / 分屏 / 预览视图 | `Ctrl+1` / `Ctrl+2` / `Ctrl+3` | 切换源代码模式 | `Ctrl+/` |
| 查找 | `Ctrl+F` | 替换 | `Ctrl+H` |
| 查找下一个 / 上一个 | `F3` / `Shift+F3` | 跳转到行 | `Ctrl+G` |
| 显示 / 隐藏侧边栏 | `Ctrl+B` | 工作区全局搜索 | `Ctrl+Shift+F` |
| 侧边栏：文件树 / 文章列表 / 大纲 | `Ctrl+Shift+1` / `2` / `3` | 切换日 / 夜主题 | `Ctrl+Shift+D` |
| 粗体 / 斜体 | `Ctrl+Shift+B` / `Ctrl+I` | 删除线 / 高亮 | `Ctrl+Shift+X` / `Ctrl+Shift+H` |
| 行内代码 / 代码块 | ``Ctrl+` `` / ``Ctrl+Shift+` `` | 插入链接 / 图片 | `Ctrl+L` / `Ctrl+Shift+I` |
| 一至六级标题 | `Ctrl+Alt+1` ~ `Ctrl+Alt+6` | 引用 | `Ctrl+Shift+Q` |
| 有序 / 无序 / 任务列表 | `Ctrl+Shift+7` / `8` / `9` | 复制为 HTML | `Ctrl+Shift+C` |
| 纯文本粘贴 | `Ctrl+Shift+V` | 增大 / 减小 / 重置字号 | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` |
| 外观与编辑器设置 | `Ctrl+,` | 快捷键设置 | `Ctrl+K` |
| 语法说明书 | `F1` | | |

> [!NOTE]
> 「欢迎主页」「导入 HTML」「导出 HTML」「导出 HTML 片段」「导出 PDF…」「打印…」「复制为 Markdown」「提升 / 降低标题级别」「插入表格…」「设为默认 Markdown 编辑器」以及「选择主题 01–05」默认未绑定快捷键，可按需自行设置，也可随时在命令面板（<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd>）中搜索执行。

## 🛠️ 构建与测试

### 环境要求

- Windows 10 / 11
- [Rust](https://www.rust-lang.org/tools/install) **1.95 及以上**：项目使用 2024 edition，且依赖的 eframe / egui 0.37 声明的最低 Rust 版本为 1.95

### 编译运行

```powershell
git clone https://github.com/czh26/ThunderMD.git
cd ThunderMD

# 开发模式运行（依赖以 opt-level = 2 编译，仅保留行号级调试信息）
cargo run

# 也可以直接打开文件
cargo run -- path\to\note.md

# 构建发布版
cargo build --release
```

发布版产物位于 `target\release\ThunderMd.exe`。构建脚本 `build.rs` 会将 `assets/icon.ico` 及产品名称写入 exe 资源。

### 运行测试

```powershell
cargo test
```

### 清理旧编译产物

修改依赖或 feature、升级 rustc 之后，Cargo 会在 `target` 中留下旧哈希目录，且不会自动清理。`clean-target.ps1` 用于清理这些过期产物：

- 同一编译单元的多个版本只保留最近编译的那份；
- 每个 crate 的增量编译缓存只保留最近 3 个；
- 通过 `cargo metadata` 找出已不在依赖图中的包（例如已删除的依赖、项目改名后的旧 exe / pdb），一并删除。

当前在用的产物会保留，不会触发全量重编译；即使误删，下次编译也只会重建对应单元。

```powershell
.\clean-target.ps1 -DryRun   # 仅列出将要删除的内容及可释放空间
.\clean-target.ps1           # 实际删除
```

> [!WARNING]
> 请勿在 `cargo` 编译过程中运行该脚本。被占用而无法删除的文件会被跳过并给出提示；若 `cargo metadata` 执行失败，脚本会跳过“已不存在的包”这项检查。

## 📂 项目结构

```text
ThunderMD/
├── .cargo/
│   └── config.toml        # MSVC 静态链接 VC++ 运行库配置（+crt-static）
├── .github/
│   └── workflows/
│       └── release.yml    # GitHub Actions 自动打包与 Release 发版工作流
├── assets/                # 应用图标（icon.png 运行时窗口图标 / icon.ico exe 资源图标）
├── build.rs               # 嵌入 Windows 图标与产品信息资源
├── clean-target.ps1       # target 目录旧产物清理脚本
├── Cargo.toml
├── LICENSE                # MIT 开源许可证
└── src/
    ├── main.rs            # 程序入口、窗口初始化、异常崩溃日志钩子
    ├── app/               # 顶层应用状态与 UI 子模块（布局、命令分发、文件读写、弹窗、会话与性能基准）
    ├── assets.rs          # 图片 / 音视频资源暂存、临时资源迁移与回滚、分类判断
    ├── backup.rs          # 崩溃自动恢复草稿快照与会话写入
    ├── clipboard.rs       # 剪贴板读写与图片粘贴落盘
    ├── code_highlight.rs  # 代码块语法高亮内核（覆盖多语言词法）
    ├── commands.rs        # 统一命令定义、中英文别名与默认快捷键
    ├── convert.rs         # HTML ↔ Markdown 清理与转换
    ├── dialog.rs          # 通用弹窗外壳与主题化 UI 组件
    ├── disk_watch.rs      # 已打开文档外部磁盘变更检测与覆盖冲突判断
    ├── document.rs        # 单文档状态、脏状态对比与解析 / 统计缓存
    ├── editor.rs          # 编辑器面板、光标行缓存、自动补全
    ├── encoding.rs        # 多编码识别、BOM / <meta> 探测与换行符规范化
    ├── export.rs          # Markdown → HTML 导出（含离线 KaTeX / Mermaid 支持）
    ├── file_assoc.rs      # Windows HKCU 文件关联（设为默认编辑器 / 取消关联 / 便携路径刷新）
    ├── file_io.rs         # 原子写入文件与孤立临时文件清理
    ├── find.rs            # 查找与替换
    ├── fonts.rs           # 系统字体扫描与按需加载
    ├── format.rs          # Markdown 格式化与列表智能编辑纯函数
    ├── highlight.rs       # 编辑区 Markdown 语法高亮、行字节索引与查找匹配叠加
    ├── html_inline.rs     # 行内 HTML / CSS 样式解析、媒体链接识别
    ├── import.rs          # HTML → Markdown 导入
    ├── jobs.rs            # 后台任务调度（大文件打开、导入、HTML / PDF 导出、图片编码）
    ├── keymap.rs          # 快捷键解析、格式化、冲突检测与匹配
    ├── manual.md          # 语法说明书数据（编译时嵌入）
    ├── manual.rs          # 语法说明书界面
    ├── markdown.rs        # Markdown 解析与排版（pulldown-cmark → Doc）
    ├── media.rs           # 音视频卡片与时长读取
    ├── palette.rs         # VS Code 式居中命令面板与快速打开文件弹窗
    ├── pdf_export.rs      # Edge / Chrome 无头 PDF 导出与系统浏览器打印
    ├── preview.rs         # 预览渲染（视口裁剪、块高缓存与折叠态同步）
    ├── scroll_sync.rs     # 编辑区与预览区双向滚动同步及插值映射
    ├── settings.rs        # 持久化设置
    ├── shortcuts_ui.rs    # 自定义快捷键窗口
    ├── sidebar/           # 侧边栏：容器与文件监听、文件树、文章列表、大纲、全局搜索
    ├── single_instance.rs # 单实例互斥量与命名管道 IPC（单窗口模式）
    ├── stats.rs           # 字数统计
    ├── tabs.rs            # 多标签页栏
    ├── textproc.rs        # 预览与导出共用的行内文本扫描器
    ├── theme.rs           # 主题内核与 5 套主题色板
    ├── welcome.rs         # 闪电启动台欢迎主页与最近文档面板
    ├── window_frame.rs    # 自绘无边框窗口框架
    └── winutil.rs         # Windows 平台工具（资源管理器定位、默认程序打开、回收站、窗口置前）
```

> [!NOTE]
> 语法说明书的内容全部来自 [`src/manual.md`](src/manual.md)，编译时通过 `include_str!` 嵌入程序。新增或修改语法条目只需编辑该文件，格式说明见文件头部注释。

## 🧱 技术栈

| 用途 | 依赖 |
|---|---|
| 语言 | Rust（2024 edition） |
| GUI 框架 | `eframe` / `egui` 0.37（glow / OpenGL 后端） |
| Markdown 解析 | `pulldown-cmark` 0.13 |
| 图片加载 | `egui_extras`、`image` |
| HTML → Markdown | `htmd` |
| 正则 | `regex` |
| 编码识别 | `encoding_rs` |
| Emoji 短码 | `emojis` |
| 字体解析 | `read-fonts` |
| 文件监听 | `notify` |
| 文件对话框 | `rfd` |
| 剪贴板 | `arboard` |
| 配置序列化 | `serde`、`serde_json` |
| Windows API | `windows-sys`、`raw-window-handle` |
| exe 资源嵌入 | `winresource`（构建依赖） |

## 🤝 贡献

欢迎通过 [Issue](https://github.com/czh26/ThunderMD/issues) 反馈问题或提出建议。

## 📄 开源协议

本项目基于 [MIT License](LICENSE) 开源，Copyright (c) 2026 czh26。

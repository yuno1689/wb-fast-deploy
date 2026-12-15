# fast-deploy

用 Rust 编写的 OpenIDEA 一键快速部署插件，功能对标 [easy-deploy](https://github.com/lin2j/easy-deploy)。

> 沙箱约束：OpenIDEA 插件是 WASM 组件，无原生 socket。本插件通过 `process:` 能力调用系统 `ssh`/`scp`/`rsync` 实现部署，并预留 HTTP Agent 传输层接口。
> 功能对齐现状与差距定性见 `.workbuddy/deliverables/fast-deploy-REA复核报告-v2.md`，本轮验收证据见 `fast-deploy-验收报告-v3.md`。

## 界面

工具窗口是一个 Web 单页（`Body::Html`，编译期嵌入 wasm），三块表格同屏，不需要逐层点开：

```
┌ 工具条：＋服务器 ＋配置 ＋命令 │ ▶部署 测试 远端 导入 导出 │ 搜索框 ┐
├──────────────┬────────────────────────────────────┤
│ 服务器        │ 上传配置（名称/本地文件/远端目录/服务器/命令） │
│ 描述 地址 端口 │────────────────────────────────────│
│ 用户 认证     │ 命令（标题/工作目录/内容/服务器）              │
├──────────────┴────────────────────────────────────┤
│ 输出（部署过程逐行滚动）                                  │
└───────────────────────────────────────────────┘
```

- 双击行编辑、右键复制/删除/测试/浏览远端、Ctrl·Shift 多选批量部署
- 数据经消息桥增量推送，页面不重建，选中与滚动状态不丢
- 窄窗口自适应：900px 以下上下堆叠，640px 以下按重要性裁列

**密码认证**：服务器可选「密码」，通过 OpenSSH 自带的 askpass（`SSH_ASKPASS_REQUIRE=force`）
取密码，不需要 sshpass；密码只存插件私有 storage，导出时脱敏，用完即清空。

## 功能

| 分类 | 能力 |
|---|---|
| 服务器 | 增 / 删（级联）/ 改 / 复制 / 搜索；按 tag 分组；连接测试；跳板机（ProxyCommand） |
| 命令 | 增 / 删 / 改 / 复制；`sharable` 标记；工作目录 + 多行命令 |
| 上传配置 | 增 / 删 / 改 / 复制；多本地路径（可用文件/目录选择器）；后缀 + 通配过滤；远端目录；前置/主/后置命令绑定；useUploadPath |
| 部署 | 单配置 / 多选批量；连接 → 前置命令 → 自动建目录 → 上传 → 后置命令 → 主命令 → 退出码判定；多选时任一失败即停 |
| 远端 | 浏览目录、进入子目录、下载、chmod |
| 日志 | 面板底部输出区 + 独立 `Fast Deploy` 输出面板，宿主任务条取消 |
| 配置管理 | 加密导出 `EasyDeploy@<版本>.json` / 选文件 + 口令导入（先预览后追加）/ 清除全部 / **从 Easy Deploy 一键迁移** |
| 设置 | 传输工具、ssh/scp/rsync 路径、连接超时、心跳、keepalive、单命令超时、自动建目录、自动弹面板 |

命令面板共 27 个命令，均以 `Fast Deploy:` 开头。

## 与 Easy Deploy 互通（导出 / 导入 / 迁移）

配置管理菜单（工具条「导入/导出」按钮，或命令面板 `导出配置` / `导入配置` / `从 Easy Deploy 迁移`）：

- **导出**：只问口令 → 写 `~/EasyDeploy@<插件版本>.json` 并打开所在目录。文件格式与 Easy Deploy 完全一致：
  AES/CBC/PKCS5，密钥 = `SHA-1(口令)` 前 16 字节，固定 IV，密文无文件头；Easy Deploy 导出的文件本插件能直接导入，反之亦然。
- **导入**：选文件 → 输口令 → **只读预览**（每台主机带多少命令/配置）→ 确认后才写入。
  写入语义照抄 Java 的 `ImportExportUtil.importConfig`：**追加**，服务器 / 命令 / 上传配置各取新 id，
  命令引用与 `proxy` 按新 id 重映射，**不去重**（重复导入会出现重复主机）。
- **从 Easy Deploy 迁移**：自动扫描三个系统的 JetBrains 配置目录里的 `options/deploy-helper-settings.xml`
  （`~/.config/JetBrains`、`~/AppData/Roaming/JetBrains`、`~/Library/Application Support/JetBrains`），
  找到就列出来点一下填入，也可以手动选文件；解析后同样先预览再写入。

**密码**：Easy Deploy 把登录密码存在 IDE 的 PasswordSafe 里，`SshServer.password` 是 `@Transient`，
所以导出件与 `deploy-helper-settings.xml` **都不含登录密码**——导入 / 迁移后需要逐台重填，面板会提示还差几台。
口令只用于加解密导出文件，不写进文件、不进日志。

两处与 Java 的**有意偏离**：

1. Java 只重映射 `commandId`，`preCommandId` / `postCommandId` 原样保留。本插件按 id 全局查命令，
   照抄会在目标服务器上执行**不相干的命令**，因此三个引用一并重映射，映射不到即置空。
2. 导入一律追加、不去重（与 Java 一致），所以同一份文件导入两次会得到两套主机——这是刻意的兼容性取舍。

导出/迁移所需的 fs 权限在清单里是 **optional**（务必保持）：`fs.write:~`（写默认导出目录）、
`fs.read:~`（从家目录读回导出件）、
`fs.read:~/.config/JetBrains` / `fs.read:~/AppData/Roaming/JetBrains` / `fs.read:~/Library/Application Support/JetBrains`（迁移扫描）。
放到 `required` 会让宿主判定清单无效、整个插件无法加载（实测）。首次使用请在 设置 › 插件 › Fast Deploy 里
勾选这几项；授权后写入 `grants.json` 账本，手工改该文件会被宿主回写覆盖。

导入有两条路，**推荐第一条**：

1. **选文件（任意路径，零授权）**：点「配置文件」右侧的按钮，走的是 web view 自己的
   `<input type="file">`——文件字节在页面里读成 base64 发给插件，插件只做解密+解析，**完全不碰 fs**。
   所以 D 盘、U 盘、桌面、网络盘都能直接导入，不需要为路径授权。
   （导出件是**原始二进制**密文，只是扩展名叫 `.json`，所以必须按字节读，不能按文本读。）
2. **填路径**：只有文件落在**当前打开的项目**里才不需要授权（走 `project.read`）；
   项目外的路径需要 `fs.read:<路径>` 覆盖，而该前缀**只能写在清单里、运行时无法追加**
   （`pick_file` 文档原话：*the choice grants no filesystem access*），所以这条路只适合项目内文件。

### 剪贴板：写可以，读不行（宿主限制）

`clipboard.read` 只对**用户发起的命令**放行，声明式 web view 发来的消息一律 `Denied`
（宿主原文：`clipboard.read (only in a command or view action the user ran)`）。因此：

- 「复制」按钮正常：`ui.copy-to-clipboard` 允许从页面写剪贴板。
- 「粘贴」按钮改为弹一个输入框，用户在框里按 `Ctrl+V`（浏览器原生粘贴，不需要任何权限），
  页面把文本发回插件解析后预填「新增」表单。
- 想真正读系统剪贴板，用命令面板：`Fast Deploy: Paste Upload Profile from Clipboard` /
`Fast Deploy: Paste Command from Clipboard`（这两条是用户发起的命令，能合法读取）。

## 目录结构

```
crates/
├── fast-deploy-core/       纯领域层（无 IDE 依赖，wasm/native 双编译）
├── fast-deploy-desktop/    原生桌面端（纯 Rust，不依赖 egui / OpenGL，见下节）
│   ├── src/{main,app,paint,text,anim,theme}.rs
│   └── src/ui/{mod,chrome,dashboard,console,widgets}.rs
├── fast-deploy-openidea/   OpenIDEA 适配器（本期实现）
│   ├── src/{lib,webui,transfer,ui,view,output,process_transport,store}.rs
│   ├── web/index.html       面板页面（宿主以声明式 web 视图加载）
│   ├── plugin.toml         清单：29 命令 / 1 视图 / 1 设置页
│   └── settings/schema.json
├── fast-deploy-vscode/     VS Code 适配器占位
└── fast-deploy-winc/       WinC 适配器占位
```

## 桌面端（纯 Rust，无 egui / 无 OpenGL）

`fast-deploy-desktop` 是一个独立进程，复用 `fast-deploy-core`，和插件版**物理隔离**：

- 配置落在 `%APPDATA%\fast-deploy\store.json`（插件版在自己 storage 里，互不覆盖）。
- 界面从零手写：**winit 0.30** 事件循环 + **softbuffer 0.4** 呈现 + **tiny-skia 0.11** 光栅 +
  **ab_glyph 0.2** 字形（按需光栅）。没有 GL 上下文、没有 C 依赖、没有 UI 框架。
- 一帧的路径：布局 → tiny-skia 画进 `Pixmap`（圆角、发丝线、渐变）→ 字形按 alpha 叠上去 →
  整块交给 softbuffer 上屏。DPI 友好：所有尺寸用逻辑像素，光栅时一次性乘缩放因子，
  字形按物理像素光栅，所以 200% 缩放下字是清晰的。
- 字形层用 ab_glyph 而非 fontdue：fontdue 加载时会把字体里全部字形轮廓预展开，
  两个微软雅黑 TTC 就要 290MB；按需光栅后整个进程常驻约 57MB（字体文件本身）。

界面：四页分段控件（主机 / 命令 / 上传 / 输出），顶栏含应用标记、标题、忙碌指示；
主机页有标签胶囊 + 搜索框 + 新建/刷新、卡片列表（测试 / 编辑 / 删除确认 + 悬停高亮 + 覆盖式滚动条）；
命令页与上传页复用列表骨架，支持新建 / 编辑 / 删除，命令页另有配置导出 / 导入；
输出页为等宽日志、软换行、贴底；状态栏显示统计 / 提示 / 配置路径。

交互全部走弹簧物理（参数按 Apple 的 response / 阻尼比语义写在 `theme.rs`，不在控件里撒魔数）：

| 场景 | response | 阻尼比 | 说明 |
|---|---|---|---|
| 按压 / 悬停 | 0.2s | 1.0 | 按下当帧就缩到 97% 并压暗，抬起回弹 |
| 分段滑块 | 0.32s | 0.86 | 轻微过冲，可中途打断 |
| 弹窗出入场 | 0.3s | 0.8 | WWDC 抽屉参数，入场位移 + 淡入 |
| 页面切换 | 0.4s | 1.0 | 内容淡入，切到一半再切回去从当前透明度继续 |

材质与无障碍：

- 弹窗背后是**真模糊**（降采样 + 盒式滤波 + tiny-skia 双线性放大），再盖半透明材质白；
  模糊结果按弹窗身份缓存，每帧只做一次透明度合成 —— 滚动路径上一帧都不算。
- 弹窗离场保留一帧像素做淡出 + 下落，出入场对称（立即模式下内容已销毁，只能靠快照）。
- 跟随系统三件套：**减弱动效**（`SPI_GETCLIENTAREAANIMATION`）、
  **降低透明度**（注册表 `Personalize\EnableTransparency`，关掉则毛玻璃降级为实色遮罩）、
  **高对比度**（`SPI_GETHIGHCONTRAST`，描边加粗加深、次级文字压深）。
- 字体按字号给光学字距（大字号收紧、小字号放松），`measure` 与逐字推进同源。
- 画面静止时不再空转：只有光标在闪时按 400ms 定时唤醒重绘（弹窗常开的 CPU 占用从 72% 降到 13%）。

```bash
cargo run -p fast-deploy-desktop            # 直接跑（窗口 1080×720，最小 560×420）
cargo test -p fast-deploy-desktop           # 33 个单测：弹簧 / 动量投射 / 滚动 / 段落截断 / DPI
```

验收用的取证开关（只影响抓帧，不影响正常使用）：

| 变量 | 作用 |
|---|---|
| `FD_CAPTURE=<path.bmp>` | 把**当前这一帧真实帧缓冲**存成 BMP 后退出 |
| `FD_CAPTURE_AT=<n>` / `FD_CAPTURE_IDLE=1` | 等第 n 帧 / 等后台任务收尾再抓 |
| `FD_SIZE=1600x900` / `FD_SCALE=2` | 指定窗口逻辑尺寸 / 覆盖光栅缩放比（核对窄窗口与高 DPI 字形） |
| `FD_PAGE=console\|commands\|profiles` / `FD_QUERY` / `FD_FOCUS=1` / `FD_PREEDIT` | 预置页面与输入态 |
| `FD_OPEN=new\|edit:ID\|new-command\|edit-command:ID\|new-profile\|edit-profile:ID` | 直接打开对应表单 |
| `FD_MOUSE=x,y` / `FD_CLICK=x,y,frame` / `FD_CLICK2=...` | 脚本化指针与点击（走同一套命中测试） |
| `FD_HOLD=x,y,按下帧,抬起帧` | 脚本化长按，用来抓"按下即反馈"的压缩态 |
| `FD_AUTO_TEST=<server id>` | 启动时对该主机跑一次真实连接测试 |
| `FD_REDUCED_MOTION=1` / `FD_REDUCE_TRANSPARENCY=1` / `FD_HIGH_CONTRAST=1` | 覆盖系统无障碍设置（默认跟系统走） |

**已知差异**：主机 / 命令 / 上传配置的 CRUD 与配置导入导出已移植；部署执行流、
自检 / 连通性复测 / 修复授权、双击行编辑、右键菜单、Ctrl·Shift 多选批量部署仍在插件端。
配置导入导出用 `%APPDATA%\fast-deploy\config-export.json` 作交换文件（无文件对话框依赖）。

## 开发

前置：Rust（rustup）、OpenIDEA 0.1.56+（Plugin API 1.19+）。

**依赖准备**：`crates/fast-deploy-openidea/Cargo.toml` 以路径依赖引用 OpenIDEA 官方 Rust SDK：

```toml
openidea-plugin = { path = "../../vendor/openidea/sdk/rust/openidea-plugin" }
```

`vendor/openidea` 是官方 SDK 的本地快照（约 44 MB），**不在本仓库内**，需自行放置：

```bash
# 方式一：从官方仓库取 SDK
git clone https://github.com/l0ng-ai/openidea vendor/openidea

# 方式二：若装了 OpenIDEA 桌面端，直接从安装目录拷 sdk/
#   目录结构需形如 vendor/openidea/sdk/rust/openidea-plugin/{Cargo.toml,src/...}
```

若只是阅读 `fast-deploy-core`（纯领域层，无 IDE 依赖），不需要这一步。

```bash
# 全部单测（core 52 + 适配器 63）
cargo test --workspace

# 构建 WASM 组件（本机用 GNU 工具链，见 .cargo/config.toml）
cargo build -p openidea-plugin-aigen-fast-deploy --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/openidea_plugin_aigen_fast_deploy.wasm \
   crates/fast-deploy-openidea/dist/plugin.wasm
```

路径链接（link）后，IDE 会感知 `plugin.toml` / `dist/plugin.wasm` 变化；若面板未刷新，用 Settings › Plugins 里的 Reload，或重启 IDE。

## 权限说明

| capability | 用途 | 风险 |
|---|---|---|
| `project.read` | 打开导出的配置文件、在编辑器中定位 | Low |
| `storage` | 保存服务器/配置/命令 | Low |
| `process:ssh` | 连接测试、建目录、执行命令、列远端目录 | High |
| `process:scp` | 上传 / 下载 | High |
| `process:rsync` | rsync 模式传输 | High |
| `clipboard` / `clipboard.read` | 复制单条配置或命令（JSON，与 Easy Deploy 互通）；读取仅限命令面板入口 | Low |
| `fs.write:~` | 把加密导出件写到默认目录 | Medium |
| `fs.read:~` | 从家目录读回加密导出件（导入） | Medium |
| `fs.read:~/.config/JetBrains`、`fs.read:~/AppData/Roaming/JetBrains`、`fs.read:~/Library/Application Support/JetBrains` | 迁移时读 Easy Deploy 的 `deploy-helper-settings.xml` | Medium |

**High 风险权限等价于在本机执行任意代码**，请只在信任的场景授权。

## 认证方式

只支持**私钥认证**：密码认证在 `process:` 模式下不可行（沙箱 `secrets` 只注入 HTTP header，进程拿不到明文，且无 TTY 交互），详见 REA 复核报告 §5.2。

- 默认私钥路径 `~/.ssh/id_rsa`，添加服务器时可改。
- 需本机已安装 OpenSSH 客户端（Windows 10/11 可选组件，或 Git for Windows 自带）。

## 已知限制

- 密码认证、私钥 passphrase：不可用（passphrase 字段已预留）
- Arthas 类热更新、终端 TTY：插件模型无等价扩展点
- SFTP 双表面板：目前是命令式远端浏览，无双表容器/进度条
- 并行部署：多选为串行下发
- 过滤：通配（glob）而非正则

## dev / prod

- **dev**：构建后 link 到 IDE，改代码重新 build 即可（必要时 Reload）。
- **prod**：`openidea-plugin pack --key aigen.key --publisher aigen` 生成 `.oiplugin`；上架社区市场需向 `l0ng-ai/openidea-plugins` 提 PR 并接受审核（见任务目标书 §11.3）。

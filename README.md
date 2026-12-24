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
├── fast-deploy-openidea/   OpenIDEA 适配器（本期实现）
│   ├── src/{lib,webui,transfer,ui,view,output,process_transport,store}.rs
│   ├── web/index.html       面板页面（宿主以声明式 web 视图加载）
│   ├── plugin.toml         清单：29 命令 / 1 视图 / 1 设置页
│   └── settings/schema.json
├── fast-deploy-vscode/     VS Code 适配器占位
└── fast-deploy-winc/       WinC 适配器占位
```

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
# 插件 workspace 单测（不含原生 Rust 桌面端）
cargo test --workspace

# 构建 WASM 组件（本机用 GNU 工具链，见 .cargo/config.toml）
cargo build -p openidea-plugin-raymond-fast-deploy --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/openidea_plugin_raymond_fast_deploy.wasm \
   crates/fast-deploy-openidea/dist/plugin.wasm
```

> 原生 Rust 界面 `crates/fast-deploy-desktop` 是**独立 workspace**（自身 `Cargo.toml` 带 `[workspace]`，
> 根 `Cargo.toml` 将其列入 `exclude`）。因此 `openidea-plugin build/pack`、根 `cargo test --workspace`
> 与 CI 都不会编译或打包原生 UI；需要单独开发桌面端时用
> `cargo test --manifest-path crates/fast-deploy-desktop/Cargo.toml`。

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
- **prod**：`openidea-plugin pack --key raymond.key --publisher raymond` 生成 `.oiplugin`；上架社区市场需向 `l0ng-ai/openidea-plugins` 提 PR 并接受审核（见任务目标书 §11.3）。

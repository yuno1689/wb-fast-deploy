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
| 配置管理 | 导出（插件私有目录）/ 导入（粘贴或选文件）/ 清除全部 |
| 设置 | 传输工具、ssh/scp/rsync 路径、连接超时、心跳、keepalive、单命令超时、自动建目录、自动弹面板 |

命令面板共 26 个命令，均以 `Fast Deploy:` 开头。

## 目录结构

```
crates/
├── fast-deploy-core/       纯领域层（无 IDE 依赖，wasm/native 双编译）
├── fast-deploy-openidea/   OpenIDEA 适配器（本期实现）
│   ├── src/{lib,webui,ui,view,output,process_transport,store}.rs
│   ├── web/index.html       面板页面（宿主以声明式 web 视图加载）
│   ├── plugin.toml         清单：26 命令 / 1 视图 / 1 设置页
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
# 全部单测（core 52 + 适配器 34）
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

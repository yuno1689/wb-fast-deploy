# Changelog

## 0.3.1 (raymond.fast-deploy) — 实时上传进度、输出精简与终端免密

### 实时上传进度

- 进程调用改为流式执行（`start_stream` + `wait(120ms)`），stdout/stderr 每读到一行立即推给 IDE 面板与 webview。
- 上传按字节推进进度：≥ 1 MiB 的文件单独成步并轮询远端 `stat -c %s`，日志打印
  `[########------------] 42% · 18.0 MB / 43.2 MB · 6.0 MB/s · app.jar`；小文件按批上传，每批起止各打印一条进度条。
- 同一进度共用一行原地刷新（webview `row` 合并，IDE 面板只写首次与终态）；失败 / 取消保留当前百分比，不清零。
- 本地大小三级降级（`fs.read` 授权树 → 当前打开的项目 → `rsync --list-only`），都不可用时单文件用
  `scp -O -v` 的 `Sending file modes` 取真实大小；仍未知则如实显示未知总量，不伪造百分比。

### 输出精简

- 日志只保留「命令 + 必要输出」：命令回显为可读形式 `$ ssh user@host 'cd …; cmd'` / `$ scp …`，隐藏 `-o …` 等内部参数。
- 去掉连接播报、前后置命令标题与退出码 0、建目录提示、上传统计、内部诊断行（降级原因只写宿主 IDE 日志）。
- 传输进程（scp/rsync）输出静默采集，仅在失败时进错误详情；`mkdir -p` 静默执行。

### 界面

- 控制台排版重做：字号 12.5px / 行高 1.72，普通输出降一档墨色作辅助，`$` 命令行满色 500 字重并留上间距；
  阶段标题用 UI 字体题签，进度行单列浅色底；ANSI SGR 转义码在前端解析上色；工具条按钮改描边样式。
- 控制台专用字体栈（开源可商用字体优先，中文显式兜底避免宋体）；Dashboard 与全局字体保持原样，不受影响。
- 去掉顶部重复的任务进度条；进度只在日志区一条动态行展示（宿主任务条与停止按钮仍由 `Task::report` 驱动）。

### 终端

- 密码认证主机点「终端」直接打开已登录会话：走 `open_terminal_session`，环境挂
  `SSH_ASKPASS` / `SSH_ASKPASS_REQUIRE=force`，进入即自动填密码；同一主机重复点击聚焦已有终端。
- 终端会话不可用时（窗口无已信任项目 / 宿主不支持）回退普通终端并提示未能自带密码；密钥认证主机行为不变。

### 打包与安全

- 原生 Rust 桌面壳（`crates/fast-deploy-desktop`）独立 workspace，OpenIDEA 插件的构建 / 打包 / CI 不再编译它，wasm 依赖剪枝。
- 保留并合并 0.3.0 (hardened) 的输入校验与参数构造：主机 / 用户名 / 私钥路径 / 位置参数白名单校验、
  `-J` 跳板机替代 `ProxyCommand` 插值、位置参数前加 `--` 终止选项。

## 0.3.0 (raymond.fast-deploy) — 发布者身份迁移 + 图标修复

- 插件 id `aigen.fast-deploy` → `raymond.fast-deploy`，publisher `aigen` → `raymond`
  （新签名密钥，旧 `aigen` 发布者与其包保留在注册表，不影响已安装用户）。
- 品牌图标改为全小写 SVG 元素 + 实色填充：OpenIDEA 注册表清洗器会把闭合标签小写化
  （`</linearGradient>` → `</lineargradient>`），带驼峰元素的图标在 `plugins-index.json`
  里变成非法 XML，市场页裂图。新图标经该变换后仍是合法 SVG。
- Cargo 包名 `openidea-plugin-aigen-fast-deploy` → `openidea-plugin-raymond-fast-deploy`，
  CI / README / Cargo.lock 同步；wasm 以新 crate 名重建，组件内名称从 `aigen` 改为 `raymond`
  （`dist/plugin.wasm` SHA-256 `dd1497769d733eec7702ca2783e08fafbded9825254a45d495f83652b21aa750`），
  签名包按新 wasm 重新生成。

## 0.3.0 (未发布) — 版本 1：按 easy-deploy 逐屏 1:1 翻译

只做「对齐」，不做美化与性能优化（那是版本 2）。

### 承载方式（真根因）
- 面板从 `Body::Html` 改成声明式 web view（`[[contributes.views]] web = "web/index.html"`）。
  前者渲染出来的页面在 IDE 里**点不动**，改完这一条按钮/弹窗才真的可用。

### 界面逐屏对齐
- **上传配置（运行态）**：七行只读（配置+`操作 ▼` / 主机 / 本地文件 / 过滤规则 / 远程目录 / 前置命令 / 后置命令），
  按钮 `Upload`(左) `Cancel`(右)。删掉自造的「执行命令」行与可编辑输入框。
- **上传配置新增**：标题行右侧 **复制 / 粘贴** 两个图标（按截图红框位置）；字段顺序、`+` 新增命令、灰字预览、
  「使用上传目录作为命令执行目录」全部照抄。
- **主机配置**：基础 / 代理 / 其它 三页签 + 表单内「连接测试」。
- **命令选择**：一行「请选择一条命令」+ 列表**上方**工具条 `+ ✎ − 复制 ▶`；双击直接执行。
- **命令编辑**：标题 + 远程目录 + 命令行内容，标题行右侧 复制 / 粘贴 / 共享。
- **更多菜单**：属性 / SFTP（置灰）/ 移除 三项。
- **配置管理**：改成弹出菜单 导入配置 / 导出配置 / 清除配置；清除要手打 `Delete All Configuration`。

### 导入：任意路径不再需要授权

- 宿主的 `fs.read` 只能按清单里声明的前缀授权，运行时无法追加（`pick_file` 也不授予访问权），
  所以「选任意路径的文件 → 插件自己读盘」在 wasm 插件里做不到。
- 改成：导入弹窗的选文件按钮用页面自己的 `<input type="file">`，字节在页面里读成 base64 发给插件，
  插件只做解密 + 解析，**完全不经 fs**。D 盘 / U 盘 / 网络盘都能直接导入。
- 导出件是**原始二进制**（AES 密文，只是扩展名叫 `.json`），必须按字节读；新增 `src/b64.rs` 自带编解码。
- 填路径这条路保留，但只对「当前打开的项目内文件」零授权（走 `project.read`）；
  被拒时的提示改成直接指向「选文件」按钮。
- 真机验证：`EasyDeploy@1.3.9-241.json` + 口令 123 → 页面读出 12848 字节 → 预览 4 台 / 22 命令 / 9 配置。

### 复制 / 粘贴：走系统剪贴板，没有 JSON 编辑框

- 「复制配置 / 复制命令」把整条按 Gson 格式序列化后写进系统剪贴板；
  「粘贴」从剪贴板读回 JSON 直接预填新增表单。
- 删掉了自造的「粘贴 JSON 文本框」——Easy Deploy 没有这个东西。

### 0.3.1 修正（真机实测发现，2026-12-11）

- **粘贴永远失败的真根因**：宿主的 `clipboard.read` 只允许「用户发起的命令 / 视图动作」调用，
  声明式 web view 发来的消息一律 `Denied`（日志原文
  `clipboard.read (only in a command or view action the user ran)`）。
  与授权无关，去设置里勾「剪贴板」也没用。
  - 页面「粘贴」按钮改成弹输入框 + 用户 `Ctrl+V`（浏览器原生粘贴，零权限），文本回插件解析后预填表单；
  - 新增命令 `paste-profile` / `paste-command`，在命令面板里**合法**读系统剪贴板（用户发起的命令）；
  - 错误提示不再一律说「去设置里授权」，而是带出宿主给的真实原因。
- **导入读不到文件**：`fs.read` 是**按路径覆盖**的，之前只声明了 `fs.write:~`，
  家目录读回来也是 Denied。修法：
  - 清单补 `fs.read:~`（optional，保持 optional，别放 required）；
  - `read_external_bytes` 先走 `host::project_of` + `Project::read_bytes`——
    导出件放在当前打开的项目里（如 `<项目>/target/EasyDeploy@x.y.z.json`）**不需要任何 fs 授权**。
- 真实件验证：`EasyDeploy@1.3.9-241.json` + 口令 `123` → 4 主机 / 22 命令 / 9 上传配置，
  走 `import` → `preview` → `import-apply` 全链路落盘，登录密码全空；错口令解不开；
  导出往返结构一致。用例：`real_json_smoke`、`real_json_import_through_message_bridge`
  （`FD_REAL_JSON=… FD_REAL_PASSWORD=…`）。

### 全局导出 / 导入 / 从 Easy Deploy 一键迁移（`src/transfer.rs`）

- **导出**：只问口令（空口令提示 `Password is blank` 并中止）→ 写 `~/EasyDeploy@<版本>.json` → 打开所在目录。
  加密与 Easy Deploy 逐位一致：`AES/CBC/PKCS5Padding`，密钥 = `SHA-1(口令 UTF-8)` 前 16 字节，
  固定 IV `776FA302D5F475520C2845DE4E569F5F`，文件为纯密文、无 header/salt；JSON 用 pretty 打印。
  导出件**不含登录密码**（对齐 Java 的 `@Transient` + PasswordSafe）。
- **导入**：选文件 → 口令 → **只读预览**（对齐 `ImportConfigPreviewDialog`）→ 确认后才写入。
  写入照抄 `ImportExportUtil.importConfig`：**追加**（服务器/命令/上传配置各取 `max+1`，空列表时第一个 id 为 2）、
  命令与上传配置挂到新主机 id、`commandId` 经 `commandIdMap` 重映射、全部导入后统一按 `sshIdMap` 重映射 `proxy`（映射不到置空）、**不去重**。
- **一键迁移**：扫描 `~/.config/JetBrains`、`~/AppData/Roaming/JetBrains`、`~/Library/Application Support/JetBrains`
  下的 `<IDE>/options/deploy-helper-settings.xml`，解析 IntelliJ XmlSerializer 写法（按字段名把字符串还原成数字/布尔，
  `UploadProfile.selected` → `isSelected`），同样先预览再写入。口令在密码框里输入，不进日志、不进文件。
- 权限：`fs.write:~` + 三个 `fs.read:<JetBrains 配置根>` **保持 optional**。实测把它们移到 `required` 后
  宿主判定清单无效、整个插件无法加载（插件页变「没有本地插件」）；已回退。首次使用要在 设置 › 插件 › Fast Deploy
  里勾选这几项，勾选结果写入 `grants.json`；手工改该文件会被宿主内存账本回写覆盖。

### 真实验证（非演示宿主）
- 用本机真实的 `deploy-helper-settings.xml`（4 台主机 / 22 条命令 / 9 个上传配置）跑解析：
  `transfer::tests::real_xml_smoke` 通过，且没有把登录密码带进来。
- 同一份真实文件经 `webui::handle` 完整走 `migrate → preview → import-apply`：
  预览计数正确，落盘后服务器 1+4、命令 22、配置 1+9，全部密码为空（`webui::tests::real_xml_migrate_through_message_bridge`）。
- 测试从环境变量 `FD_REAL_XML` 读文件，仓库里不含真实路径、主机或口令。

**与 Java 的两处有意偏离**

1. Java 只重映射 `commandId`，`preCommandId` / `postCommandId` 原样保留。本插件按 id **全局**查命令，
   照抄会在目标服务器上执行不相干的命令，故三个引用一并重映射、映射不到即置空。
2. 导入一律追加、不去重（与 Java 一致），同一份文件导入两次会得到两套主机。

### 语义对齐
- `commandId` 是 easy-deploy 的历史字段：前置、后置都空时**当作后置命令**执行，且不再有中间「主命令」步骤。
- 复制/粘贴的 JSON 与 Gson 输出一致（驼峰字段、空 id 省略、`isSelected`、`file` 的 `|true` 后缀），
  Java 版与本插件互相粘贴不丢字段。

### 已知限制
- 宿主未授予 `clipboard` / `clipboard.read`，且要求「从用户命令写剪贴板」：复制为「内容全选 + Ctrl+C」，
  粘贴为「聚焦输入框 + Ctrl+V」。宿主放开后会自动回到一键复制。
- 部署连接在 IDE 内返回 `exit=5`（同样密码在系统 shell 里可登录），失败消息已补上 `stdout` 与实际命令行，待下一轮定位。

## 0.2.0 (2026-12-10)

界面按 [easy-deploy](https://github.com/lin2j/easy-deploy) 的形态重做，并补上密码认证。
官方 16 项功能：完整 11 / 部分 2 / 未实现 3。

### 界面：树 + 弹窗 → Web 单页面板

原来的实现把功能藏在分组树和串行弹窗后面：看一条配置要点开三层，改一个字段要走一串对话框，
复制/删除要先进「更多」菜单——功能都在，但实际用不了。现在整个面板是一个 Web 单页
（`Body::Html`，编译期嵌入 wasm）：

- **服务器 / 上传配置 / 命令三块表格同屏**，列与 easy-deploy 对应（描述·地址·端口·用户·认证 / 名称·本地文件·远端目录·服务器·命令）
- **工具条**：＋服务器、＋配置、＋命令、▶部署、测试、远端、导入、导出 + 搜索框
- **双击行**编辑、**右键**复制 / 删除 / 测试 / 浏览远端 / 部署
- **Ctrl / Shift 多选**配置后批量部署
- **底部输出区**实时滚日志（部署过程逐行进面板）
- **响应式**：900px 以下改上下堆叠，640px 以下按重要性裁列——IDE 工具窗口默认只有三四百像素宽
- 数据走消息桥增量推送（`state`），不重建页面，选中行/展开状态/滚动位置不丢

### 新增：密码认证（原「平台缺口」里撤回的一条）

之前 `validate_server` 直接拒绝密码认证。现在：

- 服务器表单可选「密码」并填写登录密码，密码只存在插件私有 storage，导出配置时脱敏为 `{{!REDACTED:…}}`
- 执行时用 OpenSSH 自带的 **askpass** 机制（`SSH_ASKPASS` + `SSH_ASKPASS_REQUIRE=force`），
  写一个 `type <密码文件>` 的 `.cmd` 取密码——**不需要 sshpass**，也不额外要进程权限，
  只复用已授权的 `process:ssh` / `process:scp`
- 密码文件用完立即清空，不在磁盘留明文
- 实测：`deploy@192.0.2.10`（示例地址，CentOS 7）密码登录 → `mkdir -p` → `scp` 上传 → 远程执行，全部成功

### 新增 / 修复
- **服务器**：编辑 / 删除（级联清理配置与命令）/ 复制 / 按 tag 分组 / 搜索
- **命令**：完整增删改 + 复制 + `sharable`
- **上传配置**：增删改复制；前置 / 主 / 后置三个命令槽位可选可改（打通一键部署）
- **远端能力**：`mkdir -p`、下载、`chmod`、远端目录浏览
- **跳板机**：`proxy` 落地为 `ProxyCommand`/`-J`，自引用会被忽略
- **配置管理**：导出 / 导入（校验悬空引用）/ 清除
- **过滤**：后缀 + 通配（`*.log`、`**/tmp/*`）
- **设置**：10 项全部接线

### 变更
- 代码 1410 → 4400 行；单测 27 → 75（core 51 + 适配器 24）
- 新增 `webui` 模块承载消息协议；`view.rs` 的分组树退居命令面板路径
- 新增依赖 `serde`（`serde_json` 原本就有）

### 未实现（平台能力缺口，非裁剪）
- Arthas 类热更新、终端 TTY：插件模型没有对应扩展点
- SFTP 双栏面板：需要独立窗口形态，当前用「远端目录 + 下载」覆盖主要用途
- 并行部署：目前多选串行、失败即停

## 0.1.0 (2026-12-10)

首个版本（S0–S6 全量实现）。

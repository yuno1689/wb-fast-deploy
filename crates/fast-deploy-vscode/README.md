# fast-deploy-vscode（占位）

本期不实现。预留给 VS Code 平台的适配器。

## 接口约定

VS Code 扩展（TypeScript）不能直接加载 Rust WASM 组件（OpenIDEA 特有）。约定方案：

1. 用 `fast-deploy-core` 编译一个 native 命令行二进制（`fast-deploy-agent`），暴露 JSON-RPC over stdio。
2. VS Code 扩展用 `child_process.spawn` 启动该二进制，通过 stdio 收发 JSON-RPC。
3. 复用 core 的 `DeployPlan` / `DeployTransport` / `AppConfig`，仅替换：
   - `ConfigStore` → VS Code 的 `context.globalState` 或文件系统
   - `LogSink` → VS Code OutputChannel
   - `DeployTransport` → 可复用 ProcessTransport 的 native 版本（native 下可直接用 std::process）
4. 命令注册、配置项、树视图用 VS Code 的 `package.json` contributes 声明。

## 待办（后续版本）

- [ ] `fast-deploy-agent` binary（JSON-RPC stdio）
- [ ] VS Code 扩展壳（TypeScript）
- [ ] 配置存储适配

# fast-deploy-winc（占位）

本期不实现。预留给 WinC 平台的适配器。

## 接口约定

与 VS Code 适配器类似：

1. 复用 `fast-deploy-core` 的领域逻辑（native 二进制 + JSON-RPC）。
2. 替换宿主交互层：`ConfigStore` / `LogSink` / UI 命令注册。
3. 传输层在 native 下可直接用 std::process 调用 ssh/scp，无需 wasm 能力授权。

## 待办（后续版本）

- [ ] 确认 WinC 插件 API 形态
- [ ] 适配器实现

//! VS Code 适配器占位（本期不实现）。
//! 约定：VS Code 插件（TypeScript）通过本地 HTTP/gRPC 调用一个 Rust native 二进制，
//! 该二进制复用 fast-deploy-core 的 DeployPlan/DeployTransport，仅替换 ConfigStore 与 LogSink 实现。

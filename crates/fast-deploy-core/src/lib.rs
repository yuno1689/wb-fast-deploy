//! fast-deploy 领域层：纯 Rust，不依赖 IDE SDK，可在 wasm32-wasip2 与 native 双目标编译。
//! 职责：模型、配置、过滤、部署编排、传输抽象。宿主交互由各平台适配器实现。

pub mod config;
pub mod deploy;
pub mod filter;
pub mod model;
pub mod progress;
pub mod transport;

pub use config::{AppConfig, CascadeReport, ConfigStore, MemoryStore, Stats};
pub use deploy::{DeployOutcome, DeployPlan};
pub use filter::FilterSpec;
pub use progress::{LocalFile, UploadStep};
pub use model::{AuthType, Command, DeployProfile, PluginSetting, SshServer, TransferMode, UploadProfile};
pub use transport::{
    CmdResult, CommandSpec, DeployError, DeployTransport, LogSink, NoopLog, RemoteEntry, Status,
    TransferReport, UploadRequest,
};

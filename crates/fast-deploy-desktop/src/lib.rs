//! fast-deploy 桌面端库：复用 fast-deploy-core，替换宿主交互层。
//! 与 `fast-deploy-openidea`（WASM 插件）互不影响，两者共用领域层。

pub mod paths;
pub mod store_fs;
pub mod transport_native;

pub use store_fs::FileStore;
pub use transport_native::NativeTransport;

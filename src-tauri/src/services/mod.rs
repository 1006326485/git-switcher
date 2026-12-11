pub mod background;
pub mod credential_store;
pub mod git_backend;
pub mod git_service;
pub mod llm_service;
pub mod op_manager;
pub mod watcher;
pub mod workspace;

pub use background::BackgroundService;
pub use credential_store::{migrate_credentials, KeychainBackend, SecretBackend};
pub use git_backend::GitBackend;
pub use git_service::GitService;
pub use llm_service::LlmService;
pub use op_manager::OpManager;
pub use watcher::ProjectWatcher;
pub use workspace::WorkspaceService;

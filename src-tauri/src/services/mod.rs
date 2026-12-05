pub mod background;
pub mod git_backend;
pub mod git_service;
pub mod llm_service;
pub mod watcher;
pub mod workspace;

pub use background::BackgroundService;
pub use git_backend::GitBackend;
pub use git_service::GitService;
pub use llm_service::LlmService;
pub use watcher::ProjectWatcher;
pub use workspace::WorkspaceService;

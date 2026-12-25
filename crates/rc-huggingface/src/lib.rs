//! Headless Hugging Face Hub contracts (HF.1–HF.4 groundwork).
//!
//! This crate owns Hub identity, authorization decisions, read-only API requests,
//! reviewed selection manifests and path safety. It contains no GUI, performs no
//! network I/O by itself (transports are injected) and treats all Hub metadata,
//! model cards and file names as untrusted data. Credentials are stored only in
//! the existing owner-scoped `rc_core::secrets::SecretStore`.

pub mod auth;
pub mod download;
pub mod gguf;
pub mod hub;
pub mod library;
pub mod manifest;
pub mod register;

pub use auth::{
    AccountInfo, AccountKind, AccountManager, AuthAction, AuthDecision, AuthError, Capability,
    DeviceFlow, MemorySecretStore, OAuthFlow, OAuthStart, OAuthToken, OAuthTransport, Pkce,
};
pub use hub::{
    FileEntry, HubClient, HubError, HubRef, HubRequest, HubResponse, HubTransport, ModelInfo,
    ModelSummary, SearchPage, SearchQuery, WhoAmI, authorize_header, is_trusted_hub_host,
    parse_hub_reference, sanitize_markdown,
};

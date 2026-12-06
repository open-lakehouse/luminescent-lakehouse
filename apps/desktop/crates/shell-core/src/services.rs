//! The service directory and the proxy behind the UI's `ServiceBinding.fetch`:
//! olai-stack-host's ([`olai_stack_host::services`]), with the app's own variables.
//!
//! The UI addresses a service by its key (the API it serves, `unity-catalog`, whichever
//! implementation runs; else its trestle module id, `headwaters`; see [`ServiceKeys`]) and a
//! path; it never sees a base URL or a credential. [`Proxy`] resolves the key through the
//! [`CurrentDirectory`] the app keeps for the current environment, joins the path onto the
//! upstream's base URL (refusing anything that would leave it), adds the upstream's own
//! headers (a remote service's token) and streams the response back.
//!
//! A service can also run inside the app: an axum router the proxy calls in-process
//! ([`Proxy::with_in_process`], the reference factory), listed as `local`. It wins over the
//! directory, so the composition root registers one only where nothing is bound by hand.

pub use olai_stack_host::services::*;

/// Binds services to fixed URLs, for development and the smoke test, ahead of what the
/// current environment binds: `key=url[,key=url…]` ([`StaticDirectory::parse`]).
pub const SERVICES_VAR: &str = "LUMINESCENT_SERVICES";

/// Bearer tokens for remote services, until the shell signs in with Neon Auth:
/// `key=token[,key=token…]` ([`ServiceTokens::parse`]), e.g. a service account's `olk_` API
/// key for `unity-catalog` (docs/desktop.md).
pub const TOKENS_VAR: &str = "LUMINESCENT_SERVICE_TOKENS";

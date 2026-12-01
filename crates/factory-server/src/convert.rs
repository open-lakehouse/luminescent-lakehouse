//! factory-core's types to and from the factory.v1 wire types.

use connectrpc::ConnectError;
use factory_core::Error;

pub use factory_core::wire::{diff_entry, revision, summary};

pub fn error(e: Error) -> ConnectError {
    match e {
        Error::NotFound(m) => ConnectError::not_found(m),
        Error::AlreadyExists(m) => ConnectError::already_exists(m),
        Error::InvalidArgument(m) => ConnectError::invalid_argument(m),
        e @ Error::MissingRepo(_) => ConnectError::invalid_argument(e.to_string()),
        Error::FailedPrecondition(m) => ConnectError::failed_precondition(m),
        Error::Conflict(m) => ConnectError::aborted(m),
        Error::PermissionDenied(m) => ConnectError::permission_denied(m),
        Error::Internal(m) => {
            tracing::error!(%m, "internal error");
            ConnectError::internal(m)
        }
    }
}

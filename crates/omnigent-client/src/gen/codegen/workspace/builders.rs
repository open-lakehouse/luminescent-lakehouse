// @generated — do not edit by hand.
#![allow(unused_mut)]
#![allow(unused_imports)]

#[cfg(not(target_arch = "wasm32"))]
type BoxFut<'a, T> = ::futures::future::BoxFuture<'a, T>;
#[cfg(target_arch = "wasm32")]
type BoxFut<'a, T> = ::futures::future::LocalBoxFuture<'a, T>;
use super::client::*;
use crate::codegen::error::Result;
use crate::models::omnigent::v1::*;
use std::future::IntoFuture;

/// Builder for working copy changes
pub struct ListWorkingCopyChangesBuilder {
    client: WorkspaceClient,
    request: ListWorkingCopyChangesRequest,
}

impl ListWorkingCopyChangesBuilder {
    /// Create a new builder instance.
    /// Obtain via the corresponding method on `WorkspaceClient`.
    pub(crate) fn new(
        client: WorkspaceClient,
        session_id: impl Into<String>,
        service: impl Into<String>,
        method: impl Into<String>,
    ) -> Self {
        let request = ListWorkingCopyChangesRequest {
            session_id: session_id.into(),
            service: service.into(),
            method: method.into(),
            ..Default::default()
        };
        Self { client, request }
    }

    /// Set comparison
    pub fn with_comparison(mut self, comparison: impl Into<Option<Comparison>>) -> Self {
        self.request.comparison = {
            let comparison: ::core::option::Option<_> = comparison.into();
            buffa::MessageField::from(comparison)
        };
        self
    }
}

impl IntoFuture for ListWorkingCopyChangesBuilder {
    type Output = Result<ListWorkingCopyChangesResponse>;
    type IntoFuture = BoxFut<'static, Self::Output>;
    fn into_future(self) -> Self::IntoFuture {
        let client = self.client;
        let request = self.request;
        Box::pin(async move { client.list_working_copy_changes(&request).await })
    }
}

/// Builder for branch commits
pub struct ListBranchCommitsBuilder {
    client: WorkspaceClient,
    request: ListBranchCommitsRequest,
}

impl ListBranchCommitsBuilder {
    /// Create a new builder instance.
    /// Obtain via the corresponding method on `WorkspaceClient`.
    pub(crate) fn new(
        client: WorkspaceClient,
        session_id: impl Into<String>,
        service: impl Into<String>,
        method: impl Into<String>,
        base_revision: impl Into<String>,
        head_revision: impl Into<String>,
    ) -> Self {
        let request = ListBranchCommitsRequest {
            session_id: session_id.into(),
            service: service.into(),
            method: method.into(),
            base_revision: base_revision.into(),
            head_revision: head_revision.into(),
            ..Default::default()
        };
        Self { client, request }
    }
}

impl IntoFuture for ListBranchCommitsBuilder {
    type Output = Result<ListBranchCommitsResponse>;
    type IntoFuture = BoxFut<'static, Self::Output>;
    fn into_future(self) -> Self::IntoFuture {
        let client = self.client;
        let request = self.request;
        Box::pin(async move { client.list_branch_commits(&request).await })
    }
}

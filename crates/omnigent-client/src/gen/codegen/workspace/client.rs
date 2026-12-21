// @generated — do not edit by hand.
#![allow(unused_imports)]

use super::super::encode_path_value;
use crate::codegen::error::Result;
use crate::codegen::transport::HttpClient;
use crate::models::omnigent::v1::*;
use url::Url;

/// HTTP client for service operations
#[derive(Clone)]
pub struct WorkspaceClient {
    pub(crate) client: HttpClient,
    pub(crate) base_url: Url,
}

impl WorkspaceClient {
    /// Create a new client instance
    pub fn new(client: HttpClient, mut base_url: Url) -> Self {
        if !base_url.path().ends_with('/') {
            base_url.set_path(&format!("{}/", base_url.path()));
        }
        Self { client, base_url }
    }

    /// The working copy's changes against a comparison: `COMPARISON_KIND_LAST_COMMIT`, HEAD,
    /// lists the tracked changes and the untracked files Git doesn't ignore.
    pub async fn list_working_copy_changes(
        &self,
        request: &ListWorkingCopyChangesRequest,
    ) -> Result<ListWorkingCopyChangesResponse> {
        let formatted_path = format!(
            "v1/sessions/{}/workspace/{}/{}",
            encode_path_value(&request.session_id, false),
            encode_path_value(&request.service, false),
            encode_path_value(&request.method, false)
        );
        let url = self.base_url.join(&formatted_path)?;
        let mut body = request.clone();
        body.session_id = Default::default();
        body.service = Default::default();
        body.method = Default::default();
        let response = self.client.post(url).json(&body).send().await?;
        if !response.status().is_success() {
            return Err(crate::codegen::error::parse_error_response(response).await);
        }
        let result = response.bytes().await?;
        let options = ::buffa::json::JsonParseOptions::new().ignore_unknown_enum_values(true);
        Ok(::buffa::json::with_json_parse_options(&options, || {
            serde_json::from_slice(&result)
        })?)
    }

    /// The commits `head_revision` (HEAD when empty) has past its merge base with
    /// `base_revision`, newest first: none when the head is in the base.
    pub async fn list_branch_commits(
        &self,
        request: &ListBranchCommitsRequest,
    ) -> Result<ListBranchCommitsResponse> {
        let formatted_path = format!(
            "v1/sessions/{}/workspace/{}/{}",
            encode_path_value(&request.session_id, false),
            encode_path_value(&request.service, false),
            encode_path_value(&request.method, false)
        );
        let url = self.base_url.join(&formatted_path)?;
        let mut body = request.clone();
        body.session_id = Default::default();
        body.service = Default::default();
        body.method = Default::default();
        let response = self.client.post(url).json(&body).send().await?;
        if !response.status().is_success() {
            return Err(crate::codegen::error::parse_error_response(response).await);
        }
        let result = response.bytes().await?;
        let options = ::buffa::json::JsonParseOptions::new().ignore_unknown_enum_values(true);
        Ok(::buffa::json::with_json_parse_options(&options, || {
            serde_json::from_slice(&result)
        })?)
    }
}

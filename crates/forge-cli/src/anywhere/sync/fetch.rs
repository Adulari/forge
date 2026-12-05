//! Reading the service's change feed and the encrypted objects it points at.

use anyhow::{bail, Context, Result};
use forge_anywhere_protocol::sync::MAX_SYNC_UPLOAD_ENVELOPE_BYTES;

use super::super::send_json;
use super::{Change, ChangeFeed};

pub(super) async fn fetch_feed(
    http: &reqwest::Client,
    service_url: &str,
    access_token: &str,
    cursor: i64,
    limit: usize,
) -> Result<ChangeFeed> {
    send_json(
        http.get(format!(
            "{service_url}/v1/sync/changes?cursor={cursor}&limit={limit}"
        ))
        .bearer_auth(access_token),
    )
    .await
    .context("load encrypted sync changes")
}

/// A presigned GET that answers 404/410 names an object storage no longer holds, so no retry can
/// ever fetch it. Failing the pass on it pinned the feed cursor there for good: a device that
/// joined later (cursor 0) replayed into an early change whose object was gone and never got past
/// it, and the failure backoff starved its own uploads to ten entries per five minutes. Other
/// statuses (an expired signature, a 5xx) stay errors because a later poll can succeed.
pub(super) fn object_permanently_missing(status: reqwest::StatusCode) -> bool {
    status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::GONE
}

/// The change's encrypted object, or `None` when storage no longer holds it.
pub(super) async fn fetch_object(
    http: &reqwest::Client,
    change: &Change,
) -> Result<Option<Vec<u8>>> {
    if change.ciphertext_bytes > MAX_SYNC_UPLOAD_ENVELOPE_BYTES {
        bail!(
            "encrypted sync download exceeds {} MiB",
            MAX_SYNC_UPLOAD_ENVELOPE_BYTES / (1024 * 1024)
        );
    }
    let Some(download_url) = change.download_url.as_deref() else {
        tracing::warn!(
            cursor = change.cursor,
            record_kind = %change.record_kind,
            "Anywhere sync feed entry has no download url; skipping this change"
        );
        return Ok(None);
    };
    let response = http
        .get(download_url)
        .send()
        .await
        .context("download encrypted sync object")?;
    if object_permanently_missing(response.status()) {
        tracing::warn!(
            cursor = change.cursor,
            record_kind = %change.record_kind,
            revision = change.revision,
            "Anywhere sync object is missing from storage; skipping this change"
        );
        return Ok(None);
    }
    let bytes = response
        .error_for_status()
        .context("R2 rejected encrypted sync download")?
        .bytes()
        .await
        .context("read encrypted sync object")?;
    Ok(Some(bytes.to_vec()))
}

//! Address rules that every redirect a remote download follows must pass.

use reqwest::redirect::{Action, Attempt, Policy};
use reqwest::Url;

use std::sync::Arc;

use super::address_refusal::AddressRefusal;
use super::connect_guard::ConnectGuard;
use super::extends::{is_cloud_metadata_url, is_local_or_private_url};
use super::remote::validate_auth_redirect;

/// A redirect that Bivvy refused to follow because of the address it points at.
///
/// URLs are shown without user names, passwords, query strings or fragments.
///
/// # Example
///
/// ```
/// use bivvy::config::RedirectRefusal;
///
/// let refusal = RedirectRefusal::CloudMetadata {
///     from: "https://example.com/base.yml".to_string(),
///     to: "http://169.254.169.254/latest/meta-data/".to_string(),
/// };
/// assert!(refusal.to_string().starts_with(
///     "Refusing to follow redirect from https://example.com/base.yml to http://169.254.169.254/latest/meta-data/"
/// ));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RedirectRefusal {
    /// The redirect points at a cloud metadata service.
    #[error("Refusing to follow redirect from {from} to {to}: redirects must not reach cloud metadata addresses. Ask the owner of {from} to remove the redirect, or use a different URL")]
    CloudMetadata {
        /// The URL that answered with the redirect.
        from: String,
        /// The URL the redirect points at.
        to: String,
    },
    /// A public URL redirects to localhost or a private network address.
    #[error("Refusing to follow redirect from {from} to {to}: a public URL must not redirect to localhost or private network addresses. Ask the owner of {from} to remove the redirect, or write {to} in your own config if you trust it")]
    LocalFromPublic {
        /// The URL that answered with the redirect.
        from: String,
        /// The URL the redirect points at.
        to: String,
    },
}

/// Build the redirect policy for a download client.
///
/// Every redirect must pass [`check_redirect_target`] and the download's
/// [`ConnectGuard::check_redirect_before_connecting`]. Authenticated clients
/// also apply [`validate_auth_redirect`]; other clients follow at most ten redirects.
pub(crate) fn redirect_policy(
    auth_redirects: bool,
    require_https_redirects: bool,
    connect_guard: Arc<ConnectGuard>,
) -> Policy {
    Policy::custom(move |attempt| {
        guard_redirect(
            attempt,
            auth_redirects,
            require_https_redirects,
            &connect_guard,
        )
    })
}

fn guard_redirect(
    attempt: Attempt,
    auth_redirects: bool,
    require_https_redirects: bool,
    connect_guard: &ConnectGuard,
) -> Action {
    let previous = attempt.previous();
    let (Some(original), Some(redirected_from)) = (previous.first(), previous.last()) else {
        return attempt.stop();
    };
    if let Err(refusal) = refuse_redirect(original, redirected_from, attempt.url(), connect_guard) {
        return attempt.error(refusal);
    }
    if !auth_redirects {
        return Policy::default().redirect(attempt);
    }
    match validate_auth_redirect(
        original,
        attempt.url(),
        previous.len(),
        require_https_redirects,
    ) {
        Ok(()) => attempt.follow(),
        Err(message) => attempt.error(message),
    }
}

fn refuse_redirect(
    original: &Url,
    redirected_from: &Url,
    target: &Url,
    connect_guard: &ConnectGuard,
) -> Result<(), AddressRefusal> {
    match check_redirect_target(original, redirected_from, target) {
        Err(RedirectRefusal::LocalFromPublic { .. })
            if is_local_host(original, connect_guard)
                && is_local_host(redirected_from, connect_guard) => {}
        outcome => outcome?,
    }
    connect_guard.check_redirect_before_connecting(target)?;
    Ok(())
}

fn is_local_host(url: &Url, connect_guard: &ConnectGuard) -> bool {
    is_local_or_private_url(url.as_str())
        || url
            .host_str()
            .is_some_and(|host| connect_guard.host_resolved_local(host))
}

/// Check where a redirect points before any request is sent there.
///
/// Cloud metadata addresses are always refused. Localhost and private network
/// addresses are refused when the download started at a public URL on another
/// host, or when the redirect comes from a public URL on another host.
pub(crate) fn check_redirect_target(
    original: &Url,
    redirected_from: &Url,
    target: &Url,
) -> Result<(), RedirectRefusal> {
    if is_cloud_metadata_url(target.as_str()) {
        return Err(RedirectRefusal::CloudMetadata {
            from: shown_url(redirected_from),
            to: shown_url(target),
        });
    }
    if leaves_public_host_for_local_network(original, target)
        || leaves_public_host_for_local_network(redirected_from, target)
    {
        return Err(RedirectRefusal::LocalFromPublic {
            from: shown_url(redirected_from),
            to: shown_url(target),
        });
    }
    Ok(())
}

fn leaves_public_host_for_local_network(original: &Url, target: &Url) -> bool {
    target.host_str() != original.host_str()
        && !is_local_or_private_url(original.as_str())
        && is_local_or_private_url(target.as_str())
}

/// Show `url` without user names, passwords, query strings or fragments.
pub(crate) fn shown_url(url: &Url) -> String {
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    format!(
        "{}://{}{}{}",
        url.scheme(),
        url.host_str().unwrap_or_default(),
        port,
        url.path()
    )
}

#[cfg(test)]
mod tests;

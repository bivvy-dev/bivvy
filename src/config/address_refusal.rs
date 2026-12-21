//! Refusals for addresses that a remote download must not reach.

use std::error::Error as StdError;

use super::connect_guard::ConnectRefusal;
use super::redirect_guard::RedirectRefusal;

/// A download Bivvy stopped because of an address it would have reached.
///
/// # Example
///
/// ```
/// use bivvy::config::{AddressRefusal, RedirectRefusal};
///
/// let refusal = AddressRefusal::from(RedirectRefusal::CloudMetadata {
///     from: "https://example.com/base.yml".to_string(),
///     to: "http://169.254.169.254/".to_string(),
/// });
/// assert!(refusal.to_string().starts_with("Refusing to follow redirect"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressRefusal {
    /// A redirect pointed at a refused address.
    #[error(transparent)]
    Redirect(#[from] RedirectRefusal),
    /// A host name resolved to a refused address.
    #[error(transparent)]
    Connect(#[from] ConnectRefusal),
}

/// Find the [`AddressRefusal`] behind a failed request, if an address was refused.
pub(crate) fn address_refusal_in(error: &reqwest::Error) -> Option<AddressRefusal> {
    let mut current: Option<&(dyn StdError + 'static)> = Some(error);
    while let Some(layer) = current {
        if let Some(refusal) = layer.downcast_ref::<AddressRefusal>() {
            return Some(refusal.clone());
        }
        current = layer.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_that_fail_for_other_reasons_have_no_address_refusal() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let error = reqwest::blocking::Client::new()
            .get(format!("http://127.0.0.1:{port}/missing.yml"))
            .send()
            .unwrap_err();

        assert_eq!(address_refusal_in(&error), None);
    }
}

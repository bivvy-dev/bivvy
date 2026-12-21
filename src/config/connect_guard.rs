//! Address rules that every host a remote download connects to must pass.
//!
//! Host names are resolved by a [`ConnectGuard`] installed on each download
//! client, so the addresses are checked after resolution and before any
//! connection is opened.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::Url;

use super::address_refusal::AddressRefusal;
use super::extends::{
    classify_host_name, classify_ip, classify_resolved_ip, is_local_or_private_url, AddressClass,
};
use super::redirect_guard::shown_url;
use background_lookup::{run_in_background, LookupError};

mod background_lookup;

const PROXY_VARIABLES: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// Where the URL of a download was written.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum UrlSource {
    /// One of the user's own config files.
    #[default]
    UserConfig,
    /// A config that Bivvy downloaded.
    DownloadedConfig {
        /// The URL of the downloaded config that names the download.
        config_url: String,
    },
}

/// A connection Bivvy refused to open because of the address a host name resolved to.
///
/// URLs are shown without user names, passwords, query strings or fragments.
///
/// # Example
///
/// ```
/// use bivvy::config::ConnectRefusal;
///
/// let refusal = ConnectRefusal::CloudMetadata {
///     url: "https://configs.example/base.yml".to_string(),
///     host: "configs.example".to_string(),
///     address: "169.254.169.254".parse().unwrap(),
/// };
/// assert!(refusal.to_string().starts_with(
///     "Refusing to connect to configs.example for https://configs.example/base.yml"
/// ));
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectRefusal {
    /// The host name resolves to a cloud metadata service.
    #[error("Refusing to connect to {host} for {url}: {host} resolves to the cloud metadata address {address}. Use a different URL")]
    CloudMetadata {
        /// The URL being downloaded.
        url: String,
        /// The host name that was resolved.
        host: String,
        /// The cloud metadata address it resolved to.
        address: IpAddr,
    },
    /// The URL names a cloud metadata service by host name.
    #[error("Refusing to connect to {host} for {url}: {host} is a cloud metadata service. Use a different URL")]
    CloudMetadataName {
        /// The URL being downloaded.
        url: String,
        /// The cloud metadata host name.
        host: String,
    },
    /// A URL named by a downloaded config resolves to a local or private address.
    #[error("Refusing to connect to {host} for {url}: the URL comes from remote config {config_url}, and {host} resolves to the local or private network address {address}. Write {url} in your own config if you trust it")]
    LocalFromDownloadedConfig {
        /// The URL being downloaded.
        url: String,
        /// The host name that was resolved.
        host: String,
        /// The local or private address it resolved to.
        address: IpAddr,
        /// The downloaded config that names the URL.
        config_url: String,
    },
    /// A URL named by a downloaded config names localhost or a private network by host name.
    #[error("Refusing to connect to {host} for {url}: the URL comes from remote config {config_url}, and {host} names localhost or a private network. Write {url} in your own config if you trust it")]
    LocalNameFromDownloadedConfig {
        /// The URL being downloaded.
        url: String,
        /// The local host name.
        host: String,
        /// The downloaded config that names the URL.
        config_url: String,
    },
    /// A host name named by a downloaded config could not be resolved, so its addresses could not be checked.
    #[error("Refusing to connect to {host} for {url}: the URL comes from remote config {config_url}, and {host} could not be resolved, so its address could not be checked. Check your network connection and try again, or write {url} in your own config if you trust it")]
    UnresolvedFromDownloadedConfig {
        /// The URL being downloaded.
        url: String,
        /// The host name that could not be resolved.
        host: String,
        /// The downloaded config that names the URL.
        config_url: String,
    },
    /// A redirect from a public host led to a host that resolves to a local or private address.
    #[error("Refusing to connect to {host} for {url}: a redirect from a public host led to {host}, which resolves to the local or private network address {address}. Ask the owner of {url} to remove the redirect, or write the redirect target in your own config if you trust it")]
    LocalAfterRedirect {
        /// The URL being downloaded.
        url: String,
        /// The host name the redirect led to.
        host: String,
        /// The local or private address it resolved to.
        address: IpAddr,
    },
}

/// The transport a git template source uses, which decides how git is pinned
/// to the checked addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PinnedGitTransport {
    /// An `https://` source, pinned through `http.curloptResolve` on git 2.37+
    /// or a local HTTP CONNECT proxy on older git.
    Https,
    /// An `ssh://` or `git@host:path` source, pinned through `GIT_SSH_COMMAND`.
    Ssh,
    /// A `git://` source, pinned through a local TCP proxy.
    Git,
}

/// The addresses a git source named by a downloaded config passed the
/// address check at, which git is told to connect to instead of looking the
/// host up again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedGitAddress {
    transport: PinnedGitTransport,
    host: String,
    port: u16,
    addresses: Vec<IpAddr>,
}

impl PinnedGitAddress {
    /// Pin `host` on `port` over `transport` to `addresses`, tried in order.
    pub(crate) fn new(
        transport: PinnedGitTransport,
        host: &str,
        port: u16,
        addresses: Vec<IpAddr>,
    ) -> Self {
        Self {
            transport,
            host: host.to_string(),
            port,
            addresses,
        }
    }

    /// The transport this git source uses.
    pub(crate) fn transport(&self) -> PinnedGitTransport {
        self.transport
    }

    /// The original host name from the URL.
    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    /// The target port for the connection.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// The checked addresses to connect to, in order.
    pub(crate) fn addresses(&self) -> &[IpAddr] {
        &self.addresses
    }

    /// The `host:port:address[,address]...` entries that git passes to curl through `http.curloptResolve`.
    ///
    /// With several addresses, an entry for the first address comes before the
    /// entry that lists them all. Curl 7.59 and later replace the first entry
    /// with the list; older curl cannot read the list and skips it, so git is
    /// still pinned to the first address.
    pub(crate) fn curl_resolve_entries(&self) -> Vec<String> {
        let listed: Vec<String> = self.addresses.iter().map(curl_address).collect();
        let first_alone = listed
            .first()
            .filter(|_| listed.len() > 1)
            .map(|first| self.curl_resolve_entry(first));
        first_alone
            .into_iter()
            .chain([self.curl_resolve_entry(&listed.join(","))])
            .collect()
    }

    /// The OpenSSH `HostKeyAlias` matching the original host name and `port`.
    ///
    /// OpenSSH stores default port 22 host keys under the bare host name and
    /// non-default ports under `[host]:port`.
    pub(crate) fn ssh_host_key_alias_for_port(&self, port: u16) -> String {
        if port == 22 {
            self.host.clone()
        } else {
            format!("[{}]:{}", self.host, port)
        }
    }

    /// The OpenSSH `HostKeyAlias` matching the original host name and pinned port.
    #[cfg(test)]
    pub(crate) fn ssh_host_key_alias(&self) -> String {
        self.ssh_host_key_alias_for_port(self.port)
    }

    /// The `host=` value sent in the native `git://` request header.
    pub(crate) fn git_host_header(&self) -> String {
        if self.port == 9418 {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The `host:port` authority expected in an HTTP `CONNECT` request.
    pub(crate) fn http_connect_authority(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    fn curl_resolve_entry(&self, addresses: &str) -> String {
        format!("{}:{}:{addresses}", self.host, self.port)
    }
}

fn curl_address(address: &IpAddr) -> String {
    match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    }
}

/// Turns host names into the addresses a download connects to.
#[derive(Debug, Clone, Default)]
pub(crate) struct HostLookup {
    #[cfg(test)]
    stand_ins: std::sync::Arc<Vec<StandInHost>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResolvedAddress {
    connect_to: SocketAddr,
    classified_as: IpAddr,
}

impl ResolvedAddress {
    fn from_system(connect_to: SocketAddr) -> Self {
        Self {
            connect_to,
            classified_as: connect_to.ip(),
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone)]
struct StandInHost {
    name: String,
    delay: std::time::Duration,
    addresses: Option<Vec<ResolvedAddress>>,
}

#[cfg(test)]
impl StandInHost {
    fn answer(&self) -> std::io::Result<Vec<ResolvedAddress>> {
        std::thread::sleep(self.delay);
        self.addresses.clone().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no such host: {}", self.name),
            )
        })
    }
}

impl HostLookup {
    fn resolve(&self, host: &str) -> std::io::Result<Vec<ResolvedAddress>> {
        #[cfg(test)]
        if let Some(stand_in) = self.stand_ins.iter().find(|stand_in| stand_in.name == host) {
            return stand_in.answer();
        }
        Ok((host, 0)
            .to_socket_addrs()?
            .map(ResolvedAddress::from_system)
            .collect())
    }

    /// Send requests for each of `hosts` to `connect_to` in unit tests, judging them as public hosts.
    #[cfg(test)]
    pub(crate) fn with_public_stand_ins(self, hosts: &[&str], connect_to: SocketAddr) -> Self {
        let public_address = IpAddr::from([203, 0, 113, 10]);
        hosts.iter().fold(self, |lookup, host| {
            lookup.with_stand_in(host, connect_to, public_address)
        })
    }

    /// Send requests for `host` to `connect_to` in unit tests, judging `host` as resolving to `resolves_to`.
    #[cfg(test)]
    pub(crate) fn with_stand_in(
        self,
        host: &str,
        connect_to: SocketAddr,
        resolves_to: IpAddr,
    ) -> Self {
        self.with_slow_stand_in(host, std::time::Duration::ZERO, connect_to, resolves_to)
    }

    /// Like [`HostLookup::with_stand_in`], but each lookup of `host` takes `delay`.
    #[cfg(test)]
    pub(crate) fn with_slow_stand_in(
        self,
        host: &str,
        delay: std::time::Duration,
        connect_to: SocketAddr,
        resolves_to: IpAddr,
    ) -> Self {
        self.with_stand_in_host(StandInHost {
            name: normalized_host(host),
            delay,
            addresses: Some(vec![ResolvedAddress {
                connect_to,
                classified_as: resolves_to,
            }]),
        })
    }

    /// Resolve `host` to each of `addresses`, in order, in unit tests.
    #[cfg(test)]
    pub(crate) fn with_stand_in_addresses(self, host: &str, addresses: &[IpAddr]) -> Self {
        self.with_stand_in_host(StandInHost {
            name: normalized_host(host),
            delay: std::time::Duration::ZERO,
            addresses: Some(
                addresses
                    .iter()
                    .map(|address| ResolvedAddress::from_system(SocketAddr::new(*address, 0)))
                    .collect(),
            ),
        })
    }

    /// Fail every lookup of `host` in unit tests.
    #[cfg(test)]
    pub(crate) fn with_unresolvable_stand_in(self, host: &str) -> Self {
        self.with_stand_in_host(StandInHost {
            name: normalized_host(host),
            delay: std::time::Duration::ZERO,
            addresses: None,
        })
    }

    #[cfg(test)]
    fn with_stand_in_host(self, stand_in: StandInHost) -> Self {
        let mut stand_ins = self.stand_ins.as_ref().clone();
        stand_ins.push(stand_in);
        Self {
            stand_ins: std::sync::Arc::new(stand_ins),
        }
    }
}

/// The DNS resolver of one download, which refuses addresses the download must not reach.
///
/// Cloud metadata addresses are always refused. Local and private addresses are
/// refused when the URL comes from a downloaded config, or when a redirect from a
/// public host leads to a different host. Hosts named in proxy environment
/// variables are the user's own and are never refused for being local.
///
/// Clones share what the download has reached so far, so a lookup can run on
/// its own thread while the download's timeout keeps running.
#[derive(Clone)]
pub(crate) struct ConnectGuard {
    url: String,
    origin_host: String,
    origin_named_local: bool,
    reached: Arc<ReachedHosts>,
    source: UrlSource,
    lookup: HostLookup,
    proxy_hosts: Vec<String>,
}

/// The hosts one download, with its redirects, has connected to.
#[derive(Debug, Default)]
struct ReachedHosts {
    resolved_local: Mutex<HashSet<String>>,
    passed_through_public_host: AtomicBool,
    origin_resolved_public: AtomicBool,
}

impl ReachedHosts {
    fn record_local(&self, host: &str) {
        self.resolved_local
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.to_string());
    }

    fn resolved_local(&self, host: &str) -> bool {
        self.resolved_local
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(host)
    }

    fn record_public_host(&self) {
        self.passed_through_public_host
            .store(true, Ordering::SeqCst);
    }

    fn record_origin_resolved_public(&self) {
        self.origin_resolved_public.store(true, Ordering::SeqCst);
    }

    fn origin_resolved_public(&self) -> bool {
        self.origin_resolved_public.load(Ordering::SeqCst)
    }

    fn left_the_local_network(&self) -> bool {
        self.passed_through_public_host.load(Ordering::SeqCst) || self.origin_resolved_public()
    }
}

impl ConnectGuard {
    /// Guard the download of `url`, written in `source`.
    pub(crate) fn new(url: &str, source: UrlSource, lookup: HostLookup) -> Self {
        Self::with_proxy_hosts(url, source, lookup, proxy_hosts_from_environment())
    }

    fn with_proxy_hosts(
        url: &str,
        source: UrlSource,
        lookup: HostLookup,
        proxy_hosts: Vec<String>,
    ) -> Self {
        let parsed = Url::parse(url).ok();
        Self {
            url: shown_url_text(url),
            origin_host: parsed
                .as_ref()
                .and_then(Url::host_str)
                .map(normalized_host)
                .unwrap_or_default(),
            origin_named_local: is_local_or_private_url(url),
            reached: Arc::default(),
            source,
            lookup,
            proxy_hosts,
        }
    }

    /// Whether `host` resolved to a local or private address that this
    /// download was allowed to reach, which makes it a local host rather than
    /// a public one.
    ///
    /// Once the host of the URL itself has resolved to a public address, no
    /// host counts as local for the rest of the download.
    pub(crate) fn host_resolved_local(&self, host: &str) -> bool {
        !self.reached.origin_resolved_public()
            && self.reached.resolved_local(&normalized_host(host))
    }

    /// Check the host of the URL itself before any connection is opened.
    ///
    /// An IP address written in the URL never reaches the resolver, and a
    /// request sent through a proxy resolves only the proxy, so both are
    /// checked here.
    pub(crate) fn check_before_connecting(&self) -> Result<(), ConnectRefusal> {
        self.check_host_before_connecting(&self.origin_host)
    }

    /// Check the host a redirect points at before the redirect is followed,
    /// for the same reasons as [`ConnectGuard::check_before_connecting`].
    pub(crate) fn check_redirect_before_connecting(
        &self,
        target: &Url,
    ) -> Result<(), ConnectRefusal> {
        match target.host_str() {
            Some(host) => self.check_host_before_connecting(&normalized_host(host)),
            None => Ok(()),
        }
    }

    fn check_host_before_connecting(&self, host: &str) -> Result<(), ConnectRefusal> {
        self.check_written_host(host)?;
        if host.parse::<IpAddr>().is_ok() || self.proxy_hosts.is_empty() {
            return Ok(());
        }
        self.check_proxied_host(host, self.lookup.resolve(host))
    }

    fn check_written_host(&self, host: &str) -> Result<(), ConnectRefusal> {
        if let Ok(address) = host.parse::<IpAddr>() {
            return self.check_strictest_address(host, Some((classify_ip(address), address)));
        }
        match classify_host_name(host) {
            AddressClass::CloudMetadata => Err(ConnectRefusal::CloudMetadataName {
                url: self.url.clone(),
                host: host.to_string(),
            }),
            AddressClass::LocalOrPrivate => self.check_local_name(host),
            AddressClass::Public => Ok(()),
        }
    }

    fn check_local_name(&self, host: &str) -> Result<(), ConnectRefusal> {
        match &self.source {
            UrlSource::DownloadedConfig { config_url } => {
                Err(ConnectRefusal::LocalNameFromDownloadedConfig {
                    url: self.url.clone(),
                    host: host.to_string(),
                    config_url: shown_url_text(config_url),
                })
            }
            _ => Ok(()),
        }
    }

    fn is_proxy_host(&self, host: &str) -> bool {
        self.proxy_hosts.iter().any(|proxy_host| proxy_host == host)
    }

    fn check_proxied_host(
        &self,
        host: &str,
        resolved: std::io::Result<Vec<ResolvedAddress>>,
    ) -> Result<(), ConnectRefusal> {
        match resolved {
            Ok(addresses) => self.check_target_addresses(host, &classified(&addresses)),
            Err(error) => self.handle_unresolved_proxied_host(host, &error),
        }
    }

    fn handle_unresolved_proxied_host(
        &self,
        host: &str,
        error: &std::io::Error,
    ) -> Result<(), ConnectRefusal> {
        tracing::debug!(
            "Could not resolve {} before sending {} through a proxy: {}",
            host,
            self.url,
            error
        );
        match &self.source {
            UrlSource::DownloadedConfig { config_url } => {
                Err(self.unresolved_refusal(host, config_url))
            }
            UrlSource::UserConfig => Ok(()),
        }
    }

    fn check_resolved_host(
        &self,
        host: &str,
        config_url: &str,
    ) -> Result<Vec<ResolvedAddress>, ConnectRefusal> {
        match self.lookup.resolve(host) {
            Ok(addresses) if !addresses.is_empty() => {
                self.check_target_addresses(host, &classified(&addresses))?;
                Ok(addresses)
            }
            Ok(_) => Err(self.unresolved_refusal(host, config_url)),
            Err(error) => {
                tracing::debug!(
                    "Could not resolve {} before cloning {}: {}",
                    host,
                    self.url,
                    error
                );
                Err(self.unresolved_refusal(host, config_url))
            }
        }
    }

    fn unresolved_refusal(&self, host: &str, config_url: &str) -> ConnectRefusal {
        ConnectRefusal::UnresolvedFromDownloadedConfig {
            url: self.url.clone(),
            host: host.to_string(),
            config_url: shown_url_text(config_url),
        }
    }

    fn resolve_checked(&self, name: &str) -> Result<Vec<SocketAddr>, LookupError> {
        let host = normalized_host(name);
        let resolved = self.lookup.resolve(&host)?;
        self.check_addresses(&host, &classified(&resolved))
            .map_err(|refusal| Box::new(AddressRefusal::from(refusal)) as LookupError)?;
        Ok(resolved.iter().map(|address| address.connect_to).collect())
    }

    /// Check the addresses any host resolved to, where proxy hosts may be local.
    pub(super) fn check_addresses(
        &self,
        host: &str,
        addresses: &[IpAddr],
    ) -> Result<(), ConnectRefusal> {
        match strictest_address(addresses) {
            Some((AddressClass::LocalOrPrivate, _)) if self.is_proxy_host(host) => Ok(()),
            strictest => self.check_strictest_address(host, strictest),
        }
    }

    /// Check the addresses of the host being downloaded from, which is never the proxy.
    fn check_target_addresses(
        &self,
        host: &str,
        addresses: &[IpAddr],
    ) -> Result<(), ConnectRefusal> {
        self.check_strictest_address(host, strictest_address(addresses))
    }

    fn check_strictest_address(
        &self,
        host: &str,
        strictest: Option<(AddressClass, IpAddr)>,
    ) -> Result<(), ConnectRefusal> {
        match strictest {
            Some((AddressClass::CloudMetadata, address)) => Err(ConnectRefusal::CloudMetadata {
                url: self.url.clone(),
                host: host.to_string(),
                address,
            }),
            Some((AddressClass::LocalOrPrivate, address)) => {
                self.check_local_address(host, address)
            }
            Some((AddressClass::Public, _)) => {
                self.record_public_host(host);
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn record_public_host(&self, host: &str) {
        if self.is_proxy_host(host) {
            return;
        }
        if host == self.origin_host {
            self.reached.record_origin_resolved_public();
        } else {
            self.reached.record_public_host();
        }
    }

    fn redirects_stayed_on_the_local_network(&self) -> bool {
        let origin_is_local =
            self.origin_named_local || self.reached.resolved_local(&self.origin_host);
        origin_is_local && !self.reached.left_the_local_network()
    }

    fn origin_may_resolve_locally(&self, host: &str) -> bool {
        host == self.origin_host && !self.reached.origin_resolved_public()
    }

    fn check_local_address(&self, host: &str, address: IpAddr) -> Result<(), ConnectRefusal> {
        if let UrlSource::DownloadedConfig { config_url } = &self.source {
            return Err(ConnectRefusal::LocalFromDownloadedConfig {
                url: self.url.clone(),
                host: host.to_string(),
                address,
                config_url: shown_url_text(config_url),
            });
        }
        if self.origin_may_resolve_locally(host) || self.redirects_stayed_on_the_local_network() {
            self.reached.record_local(host);
            return Ok(());
        }
        Err(ConnectRefusal::LocalAfterRedirect {
            url: self.url.clone(),
            host: host.to_string(),
            address,
        })
    }
}

impl Resolve for ConnectGuard {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.clone();
        Box::pin(run_in_background(move || {
            guard
                .resolve_checked(name.as_str())
                .map(|addresses| Box::new(addresses.into_iter()) as Addrs)
        }))
    }
}

/// Check the host written in `url` against the address rules for `source`, without resolving it.
///
/// SCP-style git addresses such as `git@host:org/repo.git` are checked by their host.
pub(crate) fn check_written_url(url: &str, source: &UrlSource) -> Result<(), ConnectRefusal> {
    let guard = guard_for_written_url(url, source, HostLookup::default());
    guard.check_written_host(&canonical_host(&guard.origin_host))
}

/// Check the host of a git template source against the address rules for `source` before cloning.
///
/// The written host is checked like [`check_written_url`]. When a downloaded
/// config names the source, its host name is also resolved with `lookup`, and
/// the addresses it resolves to are checked too. For any git transport whose
/// host is a name, the addresses that passed are returned so git can be pinned
/// to them.
pub(crate) fn check_git_source_address(
    url: &str,
    source: &UrlSource,
    lookup: &HostLookup,
) -> Result<Option<PinnedGitAddress>, ConnectRefusal> {
    let guard = guard_for_written_url(url, source, lookup.clone());
    let host = canonical_host(&guard.origin_host);
    guard.check_written_host(&host)?;
    let is_written_address = host.parse::<IpAddr>().is_ok();
    match source {
        UrlSource::DownloadedConfig { config_url } if !is_written_address => {
            let resolved = guard.check_resolved_host(&host, config_url)?;
            Ok(git_pin(url, &resolved))
        }
        _ => Ok(None),
    }
}

fn git_pin(url: &str, resolved: &[ResolvedAddress]) -> Option<PinnedGitAddress> {
    let parsed = parse_git_url(url)?;
    let (transport, default_port) = match parsed.scheme() {
        "https" => (PinnedGitTransport::Https, 443),
        "ssh" => (PinnedGitTransport::Ssh, 22),
        "git" => (PinnedGitTransport::Git, 9418),
        _ => return None,
    };
    let host = parsed.host_str()?.to_ascii_lowercase();
    let port = parsed.port().unwrap_or(default_port);
    let addresses = resolved
        .iter()
        .map(|address| address.connect_to.ip())
        .collect();
    Some(PinnedGitAddress::new(transport, &host, port, addresses))
}

/// Parse a git URL, normalizing SCP-style `git@host:path` and bracketed non-IPv6 hosts.
pub(crate) fn parse_git_url(url: &str) -> Option<Url> {
    Url::parse(url)
        .ok()
        .or_else(|| normalize_bracketed_git_scheme_url(url).and_then(|u| Url::parse(&u).ok()))
        .or_else(|| scp_style_as_ssh_url(url).and_then(|ssh| Url::parse(&ssh).ok()))
}

fn guard_for_written_url(url: &str, source: &UrlSource, lookup: HostLookup) -> ConnectGuard {
    let checked_url = match Url::parse(url) {
        Ok(_) => url.to_string(),
        Err(_) => normalize_bracketed_git_scheme_url(url)
            .or_else(|| scp_style_as_ssh_url(url))
            .unwrap_or_else(|| url.to_string()),
    };
    ConnectGuard::new(&checked_url, source.clone(), lookup)
}

fn normalize_bracketed_git_scheme_url(url: &str) -> Option<String> {
    let (scheme, rest) = url
        .strip_prefix("ssh://")
        .map(|rest| ("ssh://", rest))
        .or_else(|| url.strip_prefix("git://").map(|rest| ("git://", rest)))?;
    let (authority, path_and_more) = match rest.find('/') {
        Some(slash) => (&rest[..slash], &rest[slash..]),
        None => (rest, ""),
    };
    let (userinfo_prefix, host_port) = match authority.rfind('@') {
        Some(at) => (&authority[..=at], &authority[at + 1..]),
        None => ("", authority),
    };
    let after_open = host_port.strip_prefix('[')?;
    let close = after_open.find(']')?;
    let inner = &after_open[..close];
    let trailing = &after_open[close + 1..];
    if inner.parse::<std::net::Ipv6Addr>().is_ok() {
        return None;
    }
    let normalized_host_port = normalize_bracketed_non_ipv6_host(inner, trailing)?;
    Some(format!(
        "{scheme}{userinfo_prefix}{normalized_host_port}{path_and_more}"
    ))
}

fn normalize_bracketed_non_ipv6_host(inner: &str, trailing: &str) -> Option<String> {
    if !trailing.is_empty() && !trailing.starts_with(':') {
        return None;
    }
    if trailing.is_empty() {
        if let Some((host, port)) = inner.rsplit_once(':') {
            if !host.contains(':') && port.parse::<u16>().is_ok() {
                return Some(format!("{host}:{port}"));
            }
        }
    }
    Some(format!("{inner}{trailing}"))
}

fn canonical_host(host: &str) -> String {
    let bracketed_if_ipv6 = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    Url::parse(&format!("http://{bracketed_if_ipv6}/"))
        .ok()
        .and_then(|parsed| parsed.host_str().map(normalized_host))
        .unwrap_or_else(|| host.to_string())
}

fn scp_style_as_ssh_url(address: &str) -> Option<String> {
    if address.contains("://") {
        return None;
    }
    let (user, rest) = address.split_once('@')?;
    if let Some(after_open) = rest.strip_prefix('[') {
        let close = after_open.find(']')?;
        let inner = &after_open[..close];
        let path = after_open[close + 1..].strip_prefix(':')?;
        let host_port = if inner.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{inner}]")
        } else {
            normalize_bracketed_non_ipv6_host(inner, "")?
        };
        return Some(format!("ssh://{user}@{host_port}/{path}"));
    }
    let (host, path) = rest.split_once(':')?;
    Some(format!("ssh://{user}@{host}/{path}"))
}

fn strictest_address(addresses: &[IpAddr]) -> Option<(AddressClass, IpAddr)> {
    addresses
        .iter()
        .map(|address| (classify_resolved_ip(*address), *address))
        .max_by_key(|(class, _)| *class)
}

fn classified(addresses: &[ResolvedAddress]) -> Vec<IpAddr> {
    addresses
        .iter()
        .map(|address| address.classified_as)
        .collect()
}

fn normalized_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn shown_url_text(url: &str) -> String {
    Url::parse(url)
        .map(|parsed| shown_url(&parsed))
        .unwrap_or_else(|_| url.to_string())
}

fn proxy_hosts_from_environment() -> Vec<String> {
    PROXY_VARIABLES
        .iter()
        .filter_map(|variable| std::env::var(variable).ok())
        .filter_map(|value| proxy_host(&value))
        .collect()
}

fn proxy_host(value: &str) -> Option<String> {
    let with_scheme = if value.contains("://") {
        value.to_string()
    } else {
        format!("http://{value}")
    };
    Url::parse(&with_scheme)
        .ok()?
        .host_str()
        .map(normalized_host)
}

#[cfg(test)]
mod tests;

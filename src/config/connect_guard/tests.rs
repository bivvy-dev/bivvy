use super::*;

const PUBLIC_ORIGIN: &str = "https://configs.example/base.yml";
const PARENT_CONFIG: &str = "https://parent.example/base.yml";

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn guard(url: &str, source: UrlSource) -> ConnectGuard {
    ConnectGuard::with_proxy_hosts(url, source, HostLookup::default(), Vec::new())
}

fn downloaded() -> UrlSource {
    UrlSource::DownloadedConfig {
        config_url: PARENT_CONFIG.to_string(),
    }
}

const METADATA_ADDRESSES: &[&str] = &[
    "169.254.169.254",
    "169.254.170.2",
    "100.100.100.200",
    "fd00:ec2::254",
    "::ffff:100.100.100.200",
    "64:ff9b::a9fe:a9fe",
    "::a9fe:a9fe",
];

const LOCAL_ADDRESSES: &[&str] = &[
    "127.0.0.1",
    "0.0.0.0",
    "10.1.2.3",
    "172.16.0.1",
    "192.168.1.20",
    "100.64.0.1",
    "100.127.255.254",
    "::1",
    "fc00::1",
    "fe80::1",
    "febf::1",
    "::ffff:10.0.0.1",
    "64:ff9b::a00:5",
    "::7f00:1",
];

#[test]
fn metadata_addresses_are_refused_for_any_url() {
    for source in [UrlSource::UserConfig, downloaded()] {
        for address in METADATA_ADDRESSES {
            let guard = guard(PUBLIC_ORIGIN, source.clone());
            assert_eq!(
                guard.check_addresses("configs.example", &[ip(address)]),
                Err(ConnectRefusal::CloudMetadata {
                    url: PUBLIC_ORIGIN.to_string(),
                    host: "configs.example".to_string(),
                    address: ip(address),
                }),
                "{address} from {source:?}"
            );
        }
    }
}

#[test]
fn local_addresses_are_allowed_for_urls_in_the_users_own_config() {
    for address in LOCAL_ADDRESSES {
        let guard = guard("https://internal.example/base.yml", UrlSource::UserConfig);
        assert_eq!(
            guard.check_addresses("internal.example", &[ip(address)]),
            Ok(()),
            "{address}"
        );
    }
}

#[test]
fn local_addresses_are_refused_for_urls_named_by_a_downloaded_config() {
    for address in LOCAL_ADDRESSES {
        let guard = guard(
            "https://reader:fake_password@internal.example/x.yml?sig=fake",
            downloaded(),
        );
        let refusal = guard
            .check_addresses("internal.example", &[ip(address)])
            .unwrap_err();
        assert_eq!(
            refusal.to_string(),
            format!("Refusing to connect to internal.example for https://internal.example/x.yml: the URL comes from remote config {PARENT_CONFIG}, and internal.example resolves to the local or private network address {address}. Write https://internal.example/x.yml in your own config if you trust it"),
        );
    }
}

#[test]
fn the_strictest_resolved_address_decides() {
    let guard = guard(PUBLIC_ORIGIN, downloaded());

    assert!(matches!(
        guard.check_addresses("configs.example", &[ip("203.0.113.7"), ip("127.0.0.1")]),
        Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("127.0.0.1")
    ));
    assert!(matches!(
        guard.check_addresses(
            "configs.example",
            &[ip("10.0.0.1"), ip("169.254.169.254"), ip("203.0.113.7")]
        ),
        Err(ConnectRefusal::CloudMetadata { address, .. }) if address == ip("169.254.169.254")
    ));
}

#[test]
fn public_addresses_are_allowed_for_any_url() {
    for source in [UrlSource::UserConfig, downloaded()] {
        let guard = guard(PUBLIC_ORIGIN, source);
        assert_eq!(
            guard.check_addresses("configs.example", &[ip("203.0.113.7"), ip("2001:db8::1")]),
            Ok(())
        );
    }
}

#[test]
fn a_redirect_from_a_public_host_to_another_host_may_not_resolve_locally() {
    let guard = guard(PUBLIC_ORIGIN, UrlSource::UserConfig);
    assert_eq!(
        guard.check_addresses("configs.example", &[ip("203.0.113.7")]),
        Ok(())
    );

    assert_eq!(
        guard.check_addresses("internal.example", &[ip("192.168.1.20")]),
        Err(ConnectRefusal::LocalAfterRedirect {
            url: PUBLIC_ORIGIN.to_string(),
            host: "internal.example".to_string(),
            address: ip("192.168.1.20"),
        })
    );
    assert_eq!(
        ConnectRefusal::LocalAfterRedirect {
            url: PUBLIC_ORIGIN.to_string(),
            host: "internal.example".to_string(),
            address: ip("192.168.1.20"),
        }
        .to_string(),
        "Refusing to connect to internal.example for https://configs.example/base.yml: a redirect from a public host led to internal.example, which resolves to the local or private network address 192.168.1.20. Ask the owner of https://configs.example/base.yml to remove the redirect, or write the redirect target in your own config if you trust it"
    );
}

#[test]
fn a_host_that_resolved_locally_may_redirect_within_the_local_network() {
    let guard = guard("https://internal.example/base.yml", UrlSource::UserConfig);
    assert_eq!(
        guard.check_addresses("internal.example", &[ip("10.0.0.5")]),
        Ok(())
    );

    assert_eq!(
        guard.check_addresses("sso.internal.example", &[ip("10.0.0.6")]),
        Ok(())
    );
}

#[test]
fn a_local_url_may_redirect_to_a_host_that_resolves_locally() {
    for origin in [
        "http://127.0.0.1:8080/base.yml",
        "http://app.localhost/base.yml",
    ] {
        let guard = guard(origin, UrlSource::UserConfig);
        assert_eq!(
            guard.check_addresses("internal.example", &[ip("127.0.0.1")]),
            Ok(()),
            "{origin}"
        );
    }
}

#[test]
fn redirects_on_the_same_host_keep_the_users_own_local_host() {
    let guard = guard("https://internal.example/base.yml", UrlSource::UserConfig);

    for _hop in 0..2 {
        assert_eq!(
            guard.check_addresses("internal.example", &[ip("127.0.0.1")]),
            Ok(())
        );
    }
}

#[test]
fn proxy_hosts_are_never_refused_for_being_local() {
    let guard = ConnectGuard::with_proxy_hosts(
        PUBLIC_ORIGIN,
        downloaded(),
        HostLookup::default(),
        vec!["proxy.corp".to_string()],
    );

    assert_eq!(
        guard.check_addresses("proxy.corp", &[ip("10.0.0.1")]),
        Ok(())
    );
    assert!(matches!(
        guard.check_addresses("proxy.corp", &[ip("169.254.169.254")]),
        Err(ConnectRefusal::CloudMetadata { .. })
    ));
    assert!(matches!(
        guard.check_addresses("other.corp", &[ip("10.0.0.1")]),
        Err(ConnectRefusal::LocalFromDownloadedConfig { .. })
    ));
}

#[test]
fn proxy_hosts_are_read_with_or_without_a_scheme() {
    assert_eq!(
        proxy_host("http://user:fake_password@PROXY-HOST:3128"),
        Some("proxy-host".to_string())
    );
    assert_eq!(
        proxy_host("proxy.corp:3128"),
        Some("proxy.corp".to_string())
    );
    assert_eq!(proxy_host("socks5://[::1]:1080"), Some("::1".to_string()));
    assert_eq!(proxy_host(""), None);
}

#[test]
fn resolving_a_stand_in_host_connects_to_its_address_after_the_check() {
    let connect_to: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    let lookup =
        HostLookup::default().with_stand_in("Internal.Example", connect_to, ip("127.0.0.1"));
    let user_guard = ConnectGuard::with_proxy_hosts(
        "http://internal.example/x.yml",
        UrlSource::UserConfig,
        lookup.clone(),
        Vec::new(),
    );
    let remote_guard = ConnectGuard::with_proxy_hosts(
        "http://internal.example/x.yml",
        downloaded(),
        lookup,
        Vec::new(),
    );

    assert_eq!(
        user_guard.resolve_checked("internal.example.").unwrap(),
        vec![connect_to]
    );
    let error = remote_guard
        .resolve_checked("internal.example")
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<AddressRefusal>(),
        Some(AddressRefusal::Connect(
            ConnectRefusal::LocalFromDownloadedConfig { .. }
        ))
    ));
}

#[test]
fn ip_addresses_written_in_the_url_are_checked_before_connecting() {
    for url in [
        "http://169.254.169.254/latest/meta-data/",
        "http://100.100.100.200/latest/meta-data/",
        "http://[fd00:ec2::254]/latest/meta-data/",
        "http://[fe80::1]/latest/meta-data/",
        "http://[febf::1]/latest/meta-data/",
    ] {
        for source in [UrlSource::UserConfig, downloaded()] {
            assert!(
                matches!(
                    guard(url, source.clone()).check_before_connecting(),
                    Err(ConnectRefusal::CloudMetadata { .. })
                ),
                "{url} from {source:?}"
            );
        }
    }
    for url in [
        "http://127.0.0.1:8080/x.yml",
        "http://[::1]/x.yml",
        "http://100.64.0.1/x.yml",
    ] {
        assert_eq!(
            guard(url, UrlSource::UserConfig).check_before_connecting(),
            Ok(()),
            "{url}"
        );
        assert!(
            matches!(
                guard(url, downloaded()).check_before_connecting(),
                Err(ConnectRefusal::LocalFromDownloadedConfig { .. })
            ),
            "{url}"
        );
    }
}

#[test]
fn host_names_are_left_to_the_resolver_when_no_proxy_is_set() {
    let lookup = HostLookup::default().with_stand_in(
        "internal.example",
        "127.0.0.1:4000".parse().unwrap(),
        ip("127.0.0.1"),
    );
    let guard = ConnectGuard::with_proxy_hosts(
        "http://internal.example/x.yml",
        downloaded(),
        lookup,
        Vec::new(),
    );

    assert_eq!(guard.check_before_connecting(), Ok(()));
    assert!(guard.resolve_checked("internal.example").is_err());
}

fn proxied_guard(url: &str, source: UrlSource, resolves_to: &str) -> ConnectGuard {
    let lookup = HostLookup::default().with_stand_in(
        "internal.example",
        "127.0.0.1:4000".parse().unwrap(),
        ip(resolves_to),
    );
    ConnectGuard::with_proxy_hosts(url, source, lookup, vec!["proxy.corp".to_string()])
}

#[test]
fn proxied_requests_check_the_target_host_before_connecting() {
    let url = "http://internal.example/x.yml";

    assert!(matches!(
        proxied_guard(url, downloaded(), "127.0.0.1").check_before_connecting(),
        Err(ConnectRefusal::LocalFromDownloadedConfig { .. })
    ));
    assert!(matches!(
        proxied_guard(url, UrlSource::UserConfig, "169.254.169.254").check_before_connecting(),
        Err(ConnectRefusal::CloudMetadata { .. })
    ));
    assert_eq!(
        proxied_guard(url, UrlSource::UserConfig, "127.0.0.1").check_before_connecting(),
        Ok(())
    );
}

fn unresolvable_proxied_guard(source: UrlSource) -> ConnectGuard {
    ConnectGuard::with_proxy_hosts(
        "https://unresolvable.example/x.yml",
        source,
        HostLookup::default().with_unresolvable_stand_in("unresolvable.example"),
        vec!["proxy.corp".to_string()],
    )
}

#[test]
fn proxied_requests_leave_unresolvable_hosts_in_the_users_own_config_to_the_proxy() {
    assert_eq!(
        unresolvable_proxied_guard(UrlSource::UserConfig).check_before_connecting(),
        Ok(())
    );
}

#[test]
fn proxied_requests_refuse_unresolvable_hosts_named_by_a_downloaded_config() {
    assert_eq!(
        unresolvable_proxied_guard(downloaded()).check_before_connecting(),
        Err(ConnectRefusal::UnresolvedFromDownloadedConfig {
            url: "https://unresolvable.example/x.yml".to_string(),
            host: "unresolvable.example".to_string(),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
}

#[test]
fn proxied_redirects_to_unresolvable_hosts_named_by_a_downloaded_config_are_refused() {
    let guard = ConnectGuard::with_proxy_hosts(
        PUBLIC_ORIGIN,
        downloaded(),
        HostLookup::default()
            .with_public_stand_ins(&["configs.example"], "127.0.0.1:4000".parse().unwrap())
            .with_unresolvable_stand_in("unresolvable.example"),
        vec!["proxy.corp".to_string()],
    );

    assert!(matches!(
        guard.check_redirect_before_connecting(&url("https://unresolvable.example/x.yml")),
        Err(ConnectRefusal::UnresolvedFromDownloadedConfig { host, .. }) if host == "unresolvable.example"
    ));
}

fn link_local_lookup() -> HostLookup {
    HostLookup::default()
        .with_stand_in_addresses("mybox.local", &[ip("fe80::1"), ip("192.168.1.5")])
}

#[test]
fn hosts_that_resolve_to_link_local_ipv6_addresses_are_allowed_in_the_users_own_config() {
    let guard = ConnectGuard::with_proxy_hosts(
        "http://mybox.local:8080/base.yml",
        UrlSource::UserConfig,
        link_local_lookup(),
        Vec::new(),
    );

    let addresses: Vec<IpAddr> = guard
        .resolve_checked("mybox.local")
        .unwrap()
        .iter()
        .map(SocketAddr::ip)
        .collect();
    assert_eq!(addresses, vec![ip("fe80::1"), ip("192.168.1.5")]);
}

#[test]
fn hosts_that_resolve_to_link_local_ipv6_addresses_are_refused_for_a_downloaded_config() {
    let guard = ConnectGuard::with_proxy_hosts(
        "http://mybox.local:8080/base.yml",
        downloaded(),
        link_local_lookup(),
        Vec::new(),
    );

    assert!(matches!(
        guard.check_addresses("mybox.local", &[ip("fe80::1")]),
        Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("fe80::1")
    ));
    assert!(guard.resolve_checked("mybox.local").is_err());
}

#[test]
fn proxied_hosts_that_resolve_to_link_local_ipv6_addresses_follow_the_local_address_rules() {
    for (source, allowed) in [(UrlSource::UserConfig, true), (downloaded(), false)] {
        let guard = ConnectGuard::with_proxy_hosts(
            "http://mybox.local:8080/base.yml",
            source.clone(),
            link_local_lookup(),
            vec!["proxy.corp".to_string()],
        );
        let result = guard.check_before_connecting();
        assert_eq!(result.is_ok(), allowed, "{source:?}: {result:?}");
        if !allowed {
            assert!(matches!(
                result,
                Err(ConnectRefusal::LocalFromDownloadedConfig { .. })
            ));
        }
    }
}

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

#[test]
fn proxied_redirects_to_another_host_that_resolves_locally_are_refused() {
    let guard = proxied_guard(PUBLIC_ORIGIN, UrlSource::UserConfig, "127.0.0.1");

    assert_eq!(
        guard.check_redirect_before_connecting(&url("http://internal.example/secret.yml")),
        Err(ConnectRefusal::LocalAfterRedirect {
            url: PUBLIC_ORIGIN.to_string(),
            host: "internal.example".to_string(),
            address: ip("127.0.0.1"),
        })
    );
}

#[test]
fn proxied_redirects_to_a_host_that_resolves_to_cloud_metadata_are_refused() {
    let guard = proxied_guard(
        "http://internal.example/x.yml",
        UrlSource::UserConfig,
        "169.254.169.254",
    );

    assert!(matches!(
        guard.check_redirect_before_connecting(&url("http://internal.example/latest/")),
        Err(ConnectRefusal::CloudMetadata { .. })
    ));
}

#[test]
fn proxied_redirects_on_the_users_own_local_host_are_followed() {
    let guard = proxied_guard(
        "http://internal.example/a.yml",
        UrlSource::UserConfig,
        "10.0.0.5",
    );

    assert_eq!(guard.check_before_connecting(), Ok(()));
    assert_eq!(
        guard.check_redirect_before_connecting(&url("http://internal.example:8080/b.yml")),
        Ok(())
    );
}

#[test]
fn redirect_targets_are_left_to_the_resolver_when_no_proxy_is_set() {
    let lookup = HostLookup::default().with_stand_in(
        "internal.example",
        "127.0.0.1:4000".parse().unwrap(),
        ip("127.0.0.1"),
    );
    let guard =
        ConnectGuard::with_proxy_hosts(PUBLIC_ORIGIN, UrlSource::UserConfig, lookup, Vec::new());

    assert_eq!(
        guard.check_redirect_before_connecting(&url("http://internal.example/secret.yml")),
        Ok(())
    );
}

#[test]
fn cloud_metadata_host_names_are_refused_before_connecting() {
    for source in [UrlSource::UserConfig, downloaded()] {
        let guard = guard(
            "http://Metadata.Google.Internal./computeMetadata/v1/",
            source,
        );

        assert_eq!(
            guard.check_before_connecting(),
            Err(ConnectRefusal::CloudMetadataName {
                url: "http://metadata.google.internal./computeMetadata/v1/".to_string(),
                host: "metadata.google.internal".to_string(),
            })
        );
    }
}

#[test]
fn local_host_names_are_refused_before_connecting_for_urls_named_by_a_downloaded_config() {
    for host in ["localhost", "app.localhost", "metadata", "instance-data"] {
        let url = format!("http://{host}/x.yml");
        assert_eq!(
            guard(&url, downloaded()).check_before_connecting(),
            Err(ConnectRefusal::LocalNameFromDownloadedConfig {
                url: url.clone(),
                host: host.to_string(),
                config_url: PARENT_CONFIG.to_string(),
            }),
            "{host}"
        );
    }
}

#[test]
fn local_host_name_refusal_explains_how_to_allow_the_url() {
    let refusal = guard("http://app.localhost/x.yml", downloaded())
        .check_before_connecting()
        .unwrap_err();

    assert_eq!(
        refusal.to_string(),
        format!("Refusing to connect to app.localhost for http://app.localhost/x.yml: the URL comes from remote config {PARENT_CONFIG}, and app.localhost names localhost or a private network. Write http://app.localhost/x.yml in your own config if you trust it")
    );
}

#[test]
fn local_host_names_are_allowed_before_connecting_for_urls_in_the_users_own_config() {
    for host in ["localhost", "app.localhost", "metadata", "instance-data"] {
        let url = format!("http://{host}/x.yml");
        assert_eq!(
            guard(&url, UrlSource::UserConfig).check_before_connecting(),
            Ok(()),
            "{host}"
        );
    }
}

#[test]
fn redirects_to_local_host_names_are_refused_for_urls_named_by_a_downloaded_config() {
    let guard = guard(PUBLIC_ORIGIN, downloaded());
    let target = Url::parse("http://app.localhost/x.yml").unwrap();

    assert_eq!(
        guard.check_redirect_before_connecting(&target),
        Err(ConnectRefusal::LocalNameFromDownloadedConfig {
            url: PUBLIC_ORIGIN.to_string(),
            host: "app.localhost".to_string(),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
}

#[test]
fn written_urls_named_by_a_downloaded_config_are_checked_without_resolving() {
    assert_eq!(
        check_written_url("http://127.0.0.1:8080/gate.sh", &downloaded()),
        Err(ConnectRefusal::LocalFromDownloadedConfig {
            url: "http://127.0.0.1:8080/gate.sh".to_string(),
            host: "127.0.0.1".to_string(),
            address: ip("127.0.0.1"),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
    assert!(matches!(
        check_written_url("http://localhost/gate.sh", &downloaded()),
        Err(ConnectRefusal::LocalNameFromDownloadedConfig { .. })
    ));
    assert!(matches!(
        check_written_url("http://[::1]/gate.sh", &downloaded()),
        Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("::1")
    ));
    assert_eq!(
        check_written_url("https://unresolvable.invalid/gate.sh", &downloaded()),
        Ok(())
    );
}

#[test]
fn written_url_refusals_do_not_show_credentials_or_queries() {
    let refusal = check_written_url(
        "http://reader:fake_password@127.0.0.1/x.sh?sig=fake_signature",
        &downloaded(),
    )
    .unwrap_err();

    assert_eq!(
        refusal,
        ConnectRefusal::LocalFromDownloadedConfig {
            url: "http://127.0.0.1/x.sh".to_string(),
            host: "127.0.0.1".to_string(),
            address: ip("127.0.0.1"),
            config_url: PARENT_CONFIG.to_string(),
        }
    );
}

#[test]
fn written_urls_in_the_users_own_config_may_name_local_hosts_but_not_metadata() {
    assert_eq!(
        check_written_url("http://127.0.0.1:8080/gate.sh", &UrlSource::UserConfig),
        Ok(())
    );
    assert_eq!(
        check_written_url("http://localhost/gate.sh", &UrlSource::UserConfig),
        Ok(())
    );
    assert_eq!(
        check_written_url("http://metadata.google.internal/x", &UrlSource::UserConfig),
        Err(ConnectRefusal::CloudMetadataName {
            url: "http://metadata.google.internal/x".to_string(),
            host: "metadata.google.internal".to_string(),
        })
    );
}

#[test]
fn scp_style_git_addresses_are_checked_by_their_host() {
    assert_eq!(
        check_written_url("git@127.0.0.1:org/templates.git", &downloaded()),
        Err(ConnectRefusal::LocalFromDownloadedConfig {
            url: "ssh://127.0.0.1/org/templates.git".to_string(),
            host: "127.0.0.1".to_string(),
            address: ip("127.0.0.1"),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
    assert!(matches!(
        check_written_url("git@[::1]:org/templates.git", &downloaded()),
        Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("::1")
    ));
    assert_eq!(
        check_written_url("git@github.com:org/templates.git", &downloaded()),
        Ok(())
    );
    assert_eq!(
        check_written_url("git@127.0.0.1:org/templates.git", &UrlSource::UserConfig),
        Ok(())
    );
}

#[test]
fn a_proxy_on_a_local_host_does_not_let_a_downloaded_config_name_that_host() {
    for (url, proxy_host) in [
        ("http://127.0.0.1:6379/x.sh", "127.0.0.1"),
        ("http://localhost:8080/admin", "localhost"),
    ] {
        let guard = ConnectGuard::with_proxy_hosts(
            url,
            downloaded(),
            HostLookup::default(),
            vec![proxy_host.to_string()],
        );
        assert!(
            matches!(
                guard.check_before_connecting(),
                Err(ConnectRefusal::LocalFromDownloadedConfig { .. }
                    | ConnectRefusal::LocalNameFromDownloadedConfig { .. })
            ),
            "{url}"
        );
    }
}

#[test]
fn a_proxied_target_host_that_matches_the_proxy_host_is_still_checked() {
    let lookup = HostLookup::default().with_stand_in(
        "proxy.corp",
        "127.0.0.1:4000".parse().unwrap(),
        ip("10.0.0.1"),
    );
    let guard = ConnectGuard::with_proxy_hosts(
        "http://proxy.corp/x.sh",
        downloaded(),
        lookup,
        vec!["proxy.corp".to_string()],
    );

    assert!(matches!(
        guard.check_before_connecting(),
        Err(ConnectRefusal::LocalFromDownloadedConfig { .. })
    ));
    assert!(guard.resolve_checked("proxy.corp").is_ok());
}

#[test]
fn written_hosts_in_shorthand_ipv4_forms_are_read_as_addresses() {
    for url in [
        "git@127.1:org/templates.git",
        "ssh://git@2130706433/org/templates.git",
        "git://0x7f.1/org/templates.git",
    ] {
        assert!(
            matches!(
                check_written_url(url, &downloaded()),
                Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("127.0.0.1")
            ),
            "{url}"
        );
    }
}

fn resolving(host: &str, resolves_to: &str) -> HostLookup {
    let unused_connect_address = SocketAddr::new(ip(resolves_to), 0);
    HostLookup::default().with_stand_in(host, unused_connect_address, ip(resolves_to))
}

#[test]
fn git_hosts_named_by_downloaded_config_are_refused_when_they_resolve_to_local_addresses() {
    let lookup = resolving("internal.example", "10.0.0.5");

    assert_eq!(
        check_git_source_address(
            "https://internal.example/org/templates.git",
            &downloaded(),
            &lookup
        ),
        Err(ConnectRefusal::LocalFromDownloadedConfig {
            url: "https://internal.example/org/templates.git".to_string(),
            host: "internal.example".to_string(),
            address: ip("10.0.0.5"),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
    assert_eq!(
        check_git_source_address(
            "git@internal.example:org/templates.git",
            &downloaded(),
            &lookup
        ),
        Err(ConnectRefusal::LocalFromDownloadedConfig {
            url: "ssh://internal.example/org/templates.git".to_string(),
            host: "internal.example".to_string(),
            address: ip("10.0.0.5"),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
}

#[test]
fn git_hosts_named_by_downloaded_config_are_refused_when_they_resolve_to_metadata_addresses() {
    let lookup = resolving("internal.example", "169.254.169.254");

    assert_eq!(
        check_git_source_address(
            "https://internal.example/org/templates.git",
            &downloaded(),
            &lookup
        ),
        Err(ConnectRefusal::CloudMetadata {
            url: "https://internal.example/org/templates.git".to_string(),
            host: "internal.example".to_string(),
            address: ip("169.254.169.254"),
        })
    );
}

#[test]
fn git_hosts_named_by_downloaded_config_that_resolve_to_public_addresses_are_allowed() {
    let lookup = resolving("templates.example", "203.0.113.10");

    assert_eq!(
        check_git_source_address(
            "https://templates.example/org/templates.git",
            &downloaded(),
            &lookup
        ),
        Ok(Some(PinnedGitAddress::new(
            PinnedGitTransport::Https,
            "templates.example",
            443,
            vec![ip("203.0.113.10")]
        )))
    );
}

#[test]
fn git_hosts_in_users_config_that_resolve_to_local_addresses_are_allowed() {
    let lookup = resolving("internal.example", "10.0.0.5");

    assert_eq!(
        check_git_source_address(
            "https://internal.example/org/templates.git",
            &UrlSource::UserConfig,
            &lookup
        ),
        Ok(None)
    );
}

#[test]
fn git_addresses_written_in_downloaded_config_are_still_checked_as_written() {
    assert_eq!(
        check_git_source_address(
            "ssh://git@127.0.0.1/org/templates.git",
            &downloaded(),
            &HostLookup::default()
        ),
        Err(ConnectRefusal::LocalFromDownloadedConfig {
            url: "ssh://127.0.0.1/org/templates.git".to_string(),
            host: "127.0.0.1".to_string(),
            address: ip("127.0.0.1"),
            config_url: PARENT_CONFIG.to_string(),
        })
    );
}

#[test]
fn https_git_hosts_named_by_downloaded_config_are_pinned_to_the_port_in_the_url() {
    let lookup = resolving("templates.example", "203.0.113.10");

    assert_eq!(
        check_git_source_address(
            "https://templates.example:8443/org/templates.git",
            &downloaded(),
            &lookup
        ),
        Ok(Some(PinnedGitAddress::new(
            PinnedGitTransport::Https,
            "templates.example",
            8443,
            vec![ip("203.0.113.10")]
        )))
    );
}

#[test]
fn ssh_and_git_protocol_hosts_named_by_downloaded_config_are_pinned_to_checked_addresses() {
    let lookup = HostLookup::default().with_stand_in_addresses(
        "templates.example",
        &[ip("203.0.113.10"), ip("2001:db8::10")],
    );
    let addresses = vec![ip("203.0.113.10"), ip("2001:db8::10")];

    for (url, transport, port) in [
        (
            "ssh://git@templates.example/org/templates.git",
            PinnedGitTransport::Ssh,
            22,
        ),
        (
            "ssh://git@templates.example:2222/org/templates.git",
            PinnedGitTransport::Ssh,
            2222,
        ),
        (
            "git@templates.example:org/templates.git",
            PinnedGitTransport::Ssh,
            22,
        ),
        (
            "git://templates.example/org/templates.git",
            PinnedGitTransport::Git,
            9418,
        ),
        (
            "git://templates.example:19418/org/templates.git",
            PinnedGitTransport::Git,
            19418,
        ),
    ] {
        assert_eq!(
            check_git_source_address(url, &downloaded(), &lookup),
            Ok(Some(PinnedGitAddress::new(
                transport,
                "templates.example",
                port,
                addresses.clone()
            ))),
            "{url}"
        );
    }
}

#[test]
fn git_addresses_written_in_downloaded_config_are_not_pinned() {
    for url in [
        "https://203.0.113.10/org/templates.git",
        "ssh://git@203.0.113.10/org/templates.git",
        "git@203.0.113.10:org/templates.git",
        "git://203.0.113.10/org/templates.git",
    ] {
        assert_eq!(
            check_git_source_address(url, &downloaded(), &HostLookup::default()),
            Ok(None),
            "{url}"
        );
    }
}

#[test]
fn pinned_ipv4_addresses_are_written_as_curl_resolve_entries() {
    let pinned = PinnedGitAddress::new(
        PinnedGitTransport::Https,
        "templates.example",
        443,
        vec![ip("203.0.113.10")],
    );

    assert_eq!(
        pinned.curl_resolve_entries(),
        ["templates.example:443:203.0.113.10"]
    );
}

#[test]
fn pinned_ipv6_addresses_are_bracketed_in_curl_resolve_entries() {
    let pinned = PinnedGitAddress::new(
        PinnedGitTransport::Https,
        "templates.example",
        443,
        vec![ip("2001:db8::10")],
    );

    assert_eq!(
        pinned.curl_resolve_entries(),
        ["templates.example:443:[2001:db8::10]"]
    );
}

#[test]
fn ssh_host_key_alias_brackets_non_default_ports() {
    let default_port = PinnedGitAddress::new(
        PinnedGitTransport::Ssh,
        "templates.example",
        22,
        vec![ip("203.0.113.10")],
    );
    let custom_port = PinnedGitAddress::new(
        PinnedGitTransport::Ssh,
        "templates.example",
        2222,
        vec![ip("203.0.113.10")],
    );

    assert_eq!(default_port.ssh_host_key_alias(), "templates.example");
    assert_eq!(custom_port.ssh_host_key_alias(), "[templates.example]:2222");
}

#[test]
fn git_host_header_includes_non_default_ports() {
    let default_port = PinnedGitAddress::new(
        PinnedGitTransport::Git,
        "templates.example",
        9418,
        vec![ip("203.0.113.10")],
    );
    let custom_port = PinnedGitAddress::new(
        PinnedGitTransport::Git,
        "templates.example",
        19418,
        vec![ip("203.0.113.10")],
    );

    assert_eq!(default_port.git_host_header(), "templates.example");
    assert_eq!(custom_port.git_host_header(), "templates.example:19418");
}

#[test]
fn bracketed_non_ipv6_hosts_in_git_and_ssh_urls_are_checked_and_pinned() {
    for url in [
        "git@[169.254.169.254]:org/templates.git",
        "ssh://git@[169.254.169.254]/org/templates.git",
        "git://[169.254.169.254]/org/templates.git",
    ] {
        for source in [UrlSource::UserConfig, downloaded()] {
            assert!(
                matches!(
                    check_written_url(url, &source),
                    Err(ConnectRefusal::CloudMetadata { address, .. })
                        if address == ip("169.254.169.254")
                ),
                "{url} for {source:?}"
            );
            assert!(
                matches!(
                    check_git_source_address(url, &source, &HostLookup::default()),
                    Err(ConnectRefusal::CloudMetadata { address, .. })
                        if address == ip("169.254.169.254")
                ),
                "{url} for {source:?}"
            );
        }
    }

    assert!(matches!(
        check_written_url("git@[127.0.0.1]:org/templates.git", &downloaded()),
        Err(ConnectRefusal::LocalFromDownloadedConfig { address, .. }) if address == ip("127.0.0.1")
    ));
    assert!(matches!(
        check_written_url("git@[localhost]:org/templates.git", &downloaded()),
        Err(ConnectRefusal::LocalNameFromDownloadedConfig { host, .. }) if host == "localhost"
    ));

    let lookup = resolving("templates.example", "203.0.113.10");
    assert_eq!(
        check_git_source_address(
            "git@[templates.example:2222]:org/templates.git",
            &downloaded(),
            &lookup
        ),
        Ok(Some(PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            2222,
            vec![ip("203.0.113.10")]
        )))
    );
    assert_eq!(
        check_git_source_address(
            "ssh://git@[templates.example]:2222/org/templates.git",
            &downloaded(),
            &lookup
        ),
        Ok(Some(PinnedGitAddress::new(
            PinnedGitTransport::Ssh,
            "templates.example",
            2222,
            vec![ip("203.0.113.10")]
        )))
    );
}

#[test]
fn git_hosts_named_by_downloaded_config_that_cannot_be_resolved_are_refused() {
    let lookup = HostLookup::default().with_unresolvable_stand_in("templates.example");

    for (url, shown) in [
        (
            "https://templates.example/org/templates.git",
            "https://templates.example/org/templates.git",
        ),
        (
            "git@templates.example:org/templates.git",
            "ssh://templates.example/org/templates.git",
        ),
    ] {
        assert_eq!(
            check_git_source_address(url, &downloaded(), &lookup),
            Err(ConnectRefusal::UnresolvedFromDownloadedConfig {
                url: shown.to_string(),
                host: "templates.example".to_string(),
                config_url: PARENT_CONFIG.to_string(),
            }),
            "{url}"
        );
    }
}

#[test]
fn unresolved_git_host_refusal_explains_what_to_do() {
    let lookup = HostLookup::default().with_unresolvable_stand_in("templates.example");

    let refusal = check_git_source_address(
        "https://templates.example/org/templates.git",
        &downloaded(),
        &lookup,
    )
    .unwrap_err();

    assert_eq!(
        refusal.to_string(),
        format!("Refusing to connect to templates.example for https://templates.example/org/templates.git: the URL comes from remote config {PARENT_CONFIG}, and templates.example could not be resolved, so its address could not be checked. Check your network connection and try again, or write https://templates.example/org/templates.git in your own config if you trust it")
    );
}

#[test]
fn git_hosts_in_users_config_that_cannot_be_resolved_are_left_to_git() {
    let lookup = HostLookup::default().with_unresolvable_stand_in("templates.example");

    assert_eq!(
        check_git_source_address(
            "https://templates.example/org/templates.git",
            &UrlSource::UserConfig,
            &lookup
        ),
        Ok(None)
    );
}

#[test]
fn a_local_origin_that_redirects_through_a_public_host_may_not_reach_a_local_host() {
    let guard = guard("http://10.0.0.5/base.yml", UrlSource::UserConfig);
    assert_eq!(
        guard.check_addresses("attacker.example", &[ip("203.0.113.7")]),
        Ok(())
    );

    assert_eq!(
        guard.check_addresses("loopback.example", &[ip("127.0.0.1")]),
        Err(ConnectRefusal::LocalAfterRedirect {
            url: "http://10.0.0.5/base.yml".to_string(),
            host: "loopback.example".to_string(),
            address: ip("127.0.0.1"),
        })
    );
}

#[test]
fn an_origin_that_resolved_locally_may_not_reach_a_local_host_through_a_public_host() {
    let guard = guard("https://internal.example/base.yml", UrlSource::UserConfig);
    assert_eq!(
        guard.check_addresses("internal.example", &[ip("10.0.0.5")]),
        Ok(())
    );
    assert_eq!(
        guard.check_addresses("attacker.example", &[ip("203.0.113.7")]),
        Ok(())
    );

    assert!(matches!(
        guard.check_addresses("sso.internal.example", &[ip("10.0.0.6")]),
        Err(ConnectRefusal::LocalAfterRedirect { address, .. }) if address == ip("10.0.0.6")
    ));
}

#[test]
fn hosts_that_resolved_locally_are_remembered_for_redirect_checks() {
    let guard = guard("https://internal.example/base.yml", UrlSource::UserConfig);
    assert!(!guard.host_resolved_local("internal.example"));

    guard
        .check_addresses("internal.example", &[ip("10.0.0.5")])
        .unwrap();
    guard
        .check_addresses("sso.internal.example", &[ip("10.0.0.6")])
        .unwrap();
    guard
        .check_addresses("mirror.example", &[ip("203.0.113.7")])
        .unwrap();

    assert!(guard.host_resolved_local("Internal.Example."));
    assert!(guard.host_resolved_local("sso.internal.example"));
    assert!(!guard.host_resolved_local("mirror.example"));
}

#[test]
fn an_origin_that_resolved_publicly_may_not_later_resolve_locally() {
    let guard = guard(PUBLIC_ORIGIN, UrlSource::UserConfig);
    assert_eq!(
        guard.check_addresses("configs.example", &[ip("203.0.113.7")]),
        Ok(())
    );

    assert_eq!(
        guard.check_addresses("configs.example", &[ip("127.0.0.1")]),
        Err(ConnectRefusal::LocalAfterRedirect {
            url: PUBLIC_ORIGIN.to_string(),
            host: "configs.example".to_string(),
            address: ip("127.0.0.1"),
        })
    );
    assert!(!guard.host_resolved_local("configs.example"));
}

#[test]
fn an_origin_that_resolved_locally_and_then_publicly_no_longer_counts_as_local() {
    let guard = guard(PUBLIC_ORIGIN, UrlSource::UserConfig);
    guard
        .check_addresses("configs.example", &[ip("127.0.0.1")])
        .unwrap();
    assert!(guard.host_resolved_local("configs.example"));

    guard
        .check_addresses("configs.example", &[ip("203.0.113.7")])
        .unwrap();

    assert!(!guard.host_resolved_local("configs.example"));
    assert_eq!(
        guard.check_addresses("internal.example", &[ip("10.0.0.5")]),
        Err(ConnectRefusal::LocalAfterRedirect {
            url: PUBLIC_ORIGIN.to_string(),
            host: "internal.example".to_string(),
            address: ip("10.0.0.5"),
        })
    );
}

#[test]
fn a_slow_host_lookup_does_not_hold_the_download_past_its_timeout() {
    let lookup = HostLookup::default().with_slow_stand_in(
        "slow.example",
        std::time::Duration::from_secs(4),
        "127.0.0.1:9".parse().unwrap(),
        ip("203.0.113.10"),
    );
    let guard = ConnectGuard::with_proxy_hosts(
        "http://slow.example/base.yml",
        UrlSource::UserConfig,
        lookup,
        Vec::new(),
    );
    let started = std::time::Instant::now();

    let client = crate::config::remote::build_http_client(
        std::time::Duration::from_millis(200),
        false,
        false,
        guard,
    )
    .unwrap();
    let error = client
        .get("http://slow.example/base.yml")
        .send()
        .unwrap_err();
    drop(client);

    assert!(error.is_timeout(), "{error}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "took {:?}",
        started.elapsed()
    );
}

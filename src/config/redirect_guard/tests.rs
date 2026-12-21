use super::*;

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

fn check(original: &str, target: &str) -> Result<(), RedirectRefusal> {
    check_redirect_target(&url(original), &url(original), &url(target))
}

#[test]
fn cloud_metadata_targets_are_refused_from_any_origin() {
    for (original, target) in [
        (
            "https://configs.example/base.yml",
            "http://169.254.169.254/latest/meta-data/",
        ),
        (
            "http://127.0.0.1:8080/base.yml",
            "http://169.254.170.2/v2/credentials",
        ),
        (
            "http://10.0.0.5/base.yml",
            "http://metadata.google.internal/computeMetadata/v1/",
        ),
        (
            "https://configs.example/base.yml",
            "http://[fd00:ec2::254]/latest/meta-data/",
        ),
        ("https://configs.example/base.yml", "http://[fe80::1]/"),
        ("http://169.254.169.254/a", "http://169.254.169.254/b"),
    ] {
        assert_eq!(
            check(original, target),
            Err(RedirectRefusal::CloudMetadata {
                from: shown_url(&url(original)),
                to: shown_url(&url(target)),
            }),
            "{original} -> {target}"
        );
    }
}

#[test]
fn public_origins_may_not_redirect_to_local_or_private_addresses() {
    for target in [
        "http://localhost:3000/base.yml",
        "http://127.0.0.1/base.yml",
        "http://0.0.0.0/base.yml",
        "http://10.1.2.3/base.yml",
        "http://172.16.0.9/base.yml",
        "http://192.168.1.20/base.yml",
        "http://[::1]/base.yml",
        "http://[fc00::7]/base.yml",
        "http://[::ffff:192.168.1.20]/base.yml",
    ] {
        assert_eq!(
            check("https://configs.example/base.yml", target),
            Err(RedirectRefusal::LocalFromPublic {
                from: "https://configs.example/base.yml".to_string(),
                to: shown_url(&url(target)),
            }),
            "{target}"
        );
    }
}

#[test]
fn local_and_private_origins_may_redirect_within_the_local_network() {
    for (original, target) in [
        ("http://localhost:3000/a.yml", "http://127.0.0.1:4000/b.yml"),
        ("http://192.168.1.20/a.yml", "http://10.0.0.8/b.yml"),
        ("http://[::1]:8080/a.yml", "http://localhost/b.yml"),
    ] {
        assert_eq!(check(original, target), Ok(()), "{original} -> {target}");
    }
}

#[test]
fn redirects_on_the_same_host_or_between_public_hosts_are_allowed() {
    for (original, target) in [
        (
            "https://configs.example/a.yml",
            "https://configs.example:8443/b.yml",
        ),
        (
            "https://configs.example/a.yml",
            "https://mirror.example/b.yml",
        ),
        (
            "http://127.0.0.1:8080/a.yml",
            "https://configs.example/b.yml",
        ),
    ] {
        assert_eq!(check(original, target), Ok(()), "{original} -> {target}");
    }
}

#[test]
fn later_hops_after_a_public_origin_may_not_reach_local_addresses() {
    let original = url("https://configs.example/base.yml");
    let mirror = url("https://mirror.example/base.yml");

    assert_eq!(
        check_redirect_target(&original, &mirror, &url("http://127.0.0.1/secret.yml")),
        Err(RedirectRefusal::LocalFromPublic {
            from: "https://mirror.example/base.yml".to_string(),
            to: "http://127.0.0.1/secret.yml".to_string(),
        })
    );
}

#[test]
fn shown_urls_leave_out_credentials_queries_and_fragments() {
    assert_eq!(
        shown_url(&url(
            "https://reader:fake_password@configs.example:8443/base.yml?sig=fake#part"
        )),
        "https://configs.example:8443/base.yml"
    );
    assert_eq!(
        shown_url(&url("http://[fd00:ec2::254]/latest/meta-data/")),
        "http://[fd00:ec2::254]/latest/meta-data/"
    );
}

#[test]
fn new_local_entries_are_refused_after_a_public_origin_and_allowed_after_a_local_one() {
    for target in [
        "http://app.localhost/base.yml",
        "http://metadata/computeMetadata/v1/",
        "http://instance-data/latest/",
        "http://100.64.0.9/base.yml",
    ] {
        assert_eq!(
            check("https://configs.example/base.yml", target),
            Err(RedirectRefusal::LocalFromPublic {
                from: "https://configs.example/base.yml".to_string(),
                to: shown_url(&url(target)),
            }),
            "{target}"
        );
        assert_eq!(
            check("http://127.0.0.1:8080/base.yml", target),
            Ok(()),
            "{target}"
        );
    }
}

#[test]
fn alibaba_metadata_redirect_target_is_refused_from_any_origin() {
    for original in [
        "https://configs.example/base.yml",
        "http://10.0.0.5/base.yml",
    ] {
        assert_eq!(
            check(original, "http://100.100.100.200/latest/meta-data/"),
            Err(RedirectRefusal::CloudMetadata {
                from: shown_url(&url(original)),
                to: "http://100.100.100.200/latest/meta-data/".to_string(),
            }),
            "{original}"
        );
    }
}

#[test]
fn a_hop_from_a_public_host_may_not_reach_local_addresses_after_a_local_origin() {
    let original = url("http://10.0.0.5/base.yml");
    let public_hop = url("https://attacker.example/base.yml");

    assert_eq!(
        check_redirect_target(&original, &public_hop, &url("http://127.0.0.1/secret.yml")),
        Err(RedirectRefusal::LocalFromPublic {
            from: "https://attacker.example/base.yml".to_string(),
            to: "http://127.0.0.1/secret.yml".to_string(),
        })
    );
}

fn guard_for(origin: &str) -> ConnectGuard {
    ConnectGuard::new(
        origin,
        crate::config::connect_guard::UrlSource::UserConfig,
        crate::config::connect_guard::HostLookup::default(),
    )
}

#[test]
fn a_redirect_chain_from_a_local_host_through_a_public_host_to_loopback_is_refused() {
    let original = url("http://10.0.0.5/base.yml");
    let guard = guard_for(original.as_str());

    assert_eq!(
        refuse_redirect(
            &original,
            &url("https://attacker.example/base.yml"),
            &url("http://127.0.0.1/secret.yml"),
            &guard
        ),
        Err(AddressRefusal::Redirect(RedirectRefusal::LocalFromPublic {
            from: "https://attacker.example/base.yml".to_string(),
            to: "http://127.0.0.1/secret.yml".to_string(),
        }))
    );
}

#[test]
fn an_origin_that_resolved_publicly_then_locally_may_not_redirect_to_another_local_host() {
    let original = url("https://configs.example/base.yml");
    let same_host_hop = url("https://configs.example:8443/x");
    let guard = guard_for(original.as_str());
    guard
        .check_addresses("configs.example", &["203.0.113.7".parse().unwrap()])
        .unwrap();
    assert!(guard
        .check_addresses("configs.example", &["127.0.0.1".parse().unwrap()])
        .is_err());

    assert_eq!(
        refuse_redirect(
            &original,
            &same_host_hop,
            &url("http://10.0.0.5/secret"),
            &guard
        ),
        Err(AddressRefusal::Redirect(RedirectRefusal::LocalFromPublic {
            from: "https://configs.example:8443/x".to_string(),
            to: "http://10.0.0.5/secret".to_string(),
        }))
    );
}

#[test]
fn a_redirect_from_a_local_origin_within_the_local_network_is_followed() {
    let original = url("http://10.0.0.5/base.yml");
    let guard = guard_for(original.as_str());

    assert_eq!(
        refuse_redirect(
            &original,
            &original,
            &url("http://127.0.0.1/next.yml"),
            &guard
        ),
        Ok(())
    );
}

//! Where each `scripts:` and `template_sources:` entry of a merged config was written.

use super::connect_guard::UrlSource;
use super::schema::BivvyConfig;

/// Record the origin of every `scripts:` and `template_sources:` entry of `merged`.
///
/// `own` is the config that extends `bases`, written in `own_origin`, and
/// `merged` is the result of merging `own` over `bases` in order. Each base
/// already carries the origins of its own entries.
pub(crate) fn record_entry_origins(
    merged: &mut BivvyConfig,
    own: &BivvyConfig,
    own_origin: &UrlSource,
    bases: &[BivvyConfig],
) {
    record_script_origins(merged, own, own_origin, bases);
    record_template_source_origins(merged, own, own_origin, bases);
}

fn record_script_origins(
    merged: &mut BivvyConfig,
    own: &BivvyConfig,
    own_origin: &UrlSource,
    bases: &[BivvyConfig],
) {
    for (key, script) in &mut merged.scripts {
        let script_from_base = bases
            .iter()
            .rev()
            .find_map(|base| base.scripts.get(key))
            .filter(|_| !own.scripts.contains_key(key));
        script.origin = script_from_base.map_or_else(
            || own_origin.clone(),
            |base_script| base_script.origin.clone(),
        );
    }
}

fn record_template_source_origins(
    merged: &mut BivvyConfig,
    own: &BivvyConfig,
    own_origin: &UrlSource,
    bases: &[BivvyConfig],
) {
    let supplying_base = bases
        .iter()
        .rev()
        .find(|base| !base.template_sources.is_empty())
        .filter(|_| own.template_sources.is_empty());
    match supplying_base {
        Some(base) => {
            for (source, supplied) in merged
                .template_sources
                .iter_mut()
                .zip(&base.template_sources)
            {
                source.origin = supplied.origin.clone();
            }
        }
        None => {
            for source in &mut merged.template_sources {
                source.origin = own_origin.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(yaml: &str) -> BivvyConfig {
        serde_yaml::from_str(yaml).unwrap()
    }

    fn downloaded_from(config_url: &str) -> UrlSource {
        UrlSource::DownloadedConfig {
            config_url: config_url.to_string(),
        }
    }

    fn base_from(config_url: &str, yaml: &str) -> BivvyConfig {
        let mut base = config(yaml);
        let own = base.clone();
        record_entry_origins(&mut base, &own, &downloaded_from(config_url), &[]);
        base
    }

    #[test]
    fn entries_of_a_config_without_bases_get_its_own_origin() {
        let own = config("scripts:\n  gate.sh:\n    url: https://own.example/gate.sh\ntemplate_sources:\n  - url: https://own.example/templates.yml\n");
        let mut merged = own.clone();

        record_entry_origins(
            &mut merged,
            &own,
            &downloaded_from("https://base.example/a.yml"),
            &[],
        );

        assert_eq!(
            merged.scripts["gate.sh"].origin,
            downloaded_from("https://base.example/a.yml")
        );
        assert_eq!(
            merged.template_sources[0].origin,
            downloaded_from("https://base.example/a.yml")
        );
    }

    #[test]
    fn scripts_take_the_origin_of_the_last_config_that_names_them() {
        let first = base_from("https://first.example/a.yml", "scripts:\n  shared.sh:\n    url: https://first.example/shared.sh\n  first.sh:\n    url: https://first.example/first.sh\n");
        let second = base_from(
            "https://second.example/b.yml",
            "scripts:\n  shared.sh:\n    url: https://second.example/shared.sh\n",
        );
        let own = config("scripts:\n  own.sh:\n    url: https://own.example/own.sh\n");
        let mut merged = config("scripts:\n  shared.sh:\n    url: https://second.example/shared.sh\n  first.sh:\n    url: https://first.example/first.sh\n  own.sh:\n    url: https://own.example/own.sh\n");

        record_entry_origins(&mut merged, &own, &UrlSource::UserConfig, &[first, second]);

        assert_eq!(
            merged.scripts["shared.sh"].origin,
            downloaded_from("https://second.example/b.yml")
        );
        assert_eq!(
            merged.scripts["first.sh"].origin,
            downloaded_from("https://first.example/a.yml")
        );
        assert_eq!(merged.scripts["own.sh"].origin, UrlSource::UserConfig);
    }

    #[test]
    fn template_sources_take_the_origin_of_the_list_that_replaced_the_others() {
        let first = base_from(
            "https://first.example/a.yml",
            "template_sources:\n  - url: https://first.example/templates.yml\n",
        );
        let second = base_from("https://second.example/b.yml", "app_name: Second\n");
        let mut merged =
            config("template_sources:\n  - url: https://first.example/templates.yml\n");

        record_entry_origins(
            &mut merged,
            &config("app_name: Own\n"),
            &UrlSource::UserConfig,
            &[first.clone(), second],
        );
        assert_eq!(
            merged.template_sources[0].origin,
            downloaded_from("https://first.example/a.yml")
        );

        let own = config("template_sources:\n  - url: https://own.example/templates.yml\n");
        let mut overridden = own.clone();
        record_entry_origins(&mut overridden, &own, &UrlSource::UserConfig, &[first]);
        assert_eq!(overridden.template_sources[0].origin, UrlSource::UserConfig);
    }
}

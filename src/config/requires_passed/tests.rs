use super::*;

fn config(yaml: &str) -> BivvyConfig {
    serde_yaml::from_str(yaml).unwrap()
}

fn messages(yaml: &str) -> Vec<String> {
    collect_requires_passed_validation_errors(&config(yaml))
        .into_iter()
        .map(|issue| issue.message)
        .collect()
}

#[test]
fn list_loads_at_every_level_and_keeps_an_empty_list() {
    let config = config(
        r#"
steps:
  lint: {command: cargo clippy}
  test:
    command: cargo test
    requires_passed: [lint, review]
    environments:
      ci: {requires_passed: []}
workflows:
  gate:
    steps: [lint, test]
    overrides:
      test: {requires_passed: [lint]}
"#,
    );

    let test = &config.steps["test"];
    let names = |names: &[&str]| Some(names.iter().map(ToString::to_string).collect::<Vec<_>>());
    assert_eq!(test.requires_passed, names(&["lint", "review"]));
    assert_eq!(test.scoping.environments["ci"].requires_passed, names(&[]));
    assert_eq!(
        config.workflows["gate"].overrides["test"].requires_passed,
        names(&["lint"])
    );
    assert_eq!(config.steps["lint"].requires_passed, None);
}

#[test]
fn repeated_names_count_once_in_their_listed_order() {
    let names = ["review", "lint", "review"].map(str::to_string);

    assert_eq!(unique_step_names(&names), ["review", "lint"]);
}

#[test]
fn unlisted_requirement_is_described_for_each_kind_of_file() {
    for (yaml, file, place) in [
        (
            "steps: {test: {requires_passed: {steps: [lint], hard: false}}}",
            YamlFile::Config,
            "Step 'test'",
        ),
        (
            "requires_passed: {steps: [lint]}",
            YamlFile::Step("test"),
            "Step 'test'",
        ),
        (
            "environments: {ci: {requires_passed: lint}}",
            YamlFile::Step("test"),
            "Step 'test' environment 'ci'",
        ),
        (
            "overrides: {test: {requires_passed: {steps: [lint]}}}",
            YamlFile::Workflow("gate"),
            "Workflow 'gate' override for step 'test'",
        ),
        (
            "workflow: {overrides: {test: {requires_passed: {steps: [lint]}}}}",
            YamlFile::Workflow("gate"),
            "Workflow 'gate' override for step 'test'",
        ),
    ] {
        let value: Value = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(
            describe_unlisted_requirement(&value, file),
            Some(format!("{place}: requires_passed takes a list of step names. Write it as requires_passed: [lint]")),
            "{yaml}"
        );
    }
}

#[test]
fn listed_requirements_and_other_mistakes_keep_the_yaml_error() {
    let content = "steps: {test: {requires_passed: [lint], depends_on: {}}}";
    let error = serde_yaml::from_str::<BivvyConfig>(content).unwrap_err();

    assert_eq!(
        describe_parse_error(content, &error, YamlFile::Config),
        error.to_string()
    );
}

#[test]
fn cycle_is_reported_once_with_the_place_that_makes_it() {
    let steps = "steps:\n  lint: {command: cargo clippy, LINT}\n  test: {command: cargo test, requires_passed: [lint]}\n";
    let base = steps.replace("LINT", "depends_on: [test]");
    assert_eq!(
        messages(&base),
        ["Circular requires_passed dependency detected: lint -> test -> lint"]
    );

    let environment = steps.replace("LINT", "environments: {ci: {depends_on: [test]}}");
    assert_eq!(
        messages(&environment),
        ["Circular requires_passed dependency detected in environment 'ci': lint -> test -> lint"]
    );

    let included = format!(
        "{}workflows:\n  inner:\n    steps: [lint, test]\n    overrides: {{lint: {{requires_passed: [test]}}}}\n  outer:\n    steps: [workflow: inner]\n",
        steps.replace("LINT", "title: Lint")
    );
    assert_eq!(
        messages(&included),
        ["Circular requires_passed dependency detected in workflow 'inner': lint -> test -> lint"]
    );
}

#[test]
fn override_that_breaks_a_cycle_everywhere_it_applies_is_valid() {
    let yaml = r#"
steps:
  lint: {command: cargo clippy, environments: {ci: {requires_passed: [test]}}}
  test:
    command: cargo test
    requires_passed: [lint]
    environments: {ci: {requires_passed: []}}
"#;

    assert_eq!(messages(yaml), Vec::<String>::new());
}

#[test]
fn ordinary_dependency_cycle_is_left_to_its_own_check() {
    let yaml = "steps:\n  a: {command: git status, depends_on: [b]}\n  b: {command: git status, depends_on: [a]}\n";

    assert_eq!(messages(yaml), Vec::<String>::new());
}

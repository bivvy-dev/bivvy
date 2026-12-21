//! Checks that the committed `generated/schema.json` matches `bivvy schema`.

use std::fs;
use std::path::Path;

use serde_json::Value;
use tempfile::TempDir;

use crate::support::bivvy_cmd;

fn committed_schema() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("generated/schema.json");
    let contents = fs::read_to_string(&path).expect("generated/schema.json is readable");
    serde_json::from_str(&contents).expect("generated/schema.json is valid JSON")
}

#[test]
fn bivvy_schema_output_matches_committed_generated_schema() {
    let temp = TempDir::new().unwrap();
    let home = temp.path().join("home");
    let project = temp.path().join("project");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&project).unwrap();

    let output = bivvy_cmd(&project, &home)
        .arg("schema")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let printed: Value = serde_json::from_slice(&output).expect("bivvy schema prints JSON");

    assert_eq!(
        printed,
        committed_schema(),
        "generated/schema.json is out of date; regenerate it with scripts/generate-schema.sh"
    );
}

#[test]
fn committed_generated_schema_accepts_weight_alias_on_steps() {
    let schema = committed_schema();
    for definition in ["StepConfig", "StepOverride", "StepEnvironmentOverride"] {
        let properties = &schema["$defs"][definition]["properties"];
        assert!(
            properties["weight"].is_object(),
            "{definition} in generated/schema.json should list `weight`"
        );
        assert_eq!(
            properties["weight"]["anyOf"], properties["slot_weight"]["anyOf"],
            "{definition} in generated/schema.json should accept `weight`"
        );
    }
}

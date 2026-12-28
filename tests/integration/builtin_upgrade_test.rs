//! Tests that bivvy's own templates settle after an upgrade from bivvy 1.12.0.

use std::fs;

use crate::builtin_installs_test::{installed, INSTALLS};
use crate::builtin_migrations_test::{migration_project, MIGRATIONS};
use crate::result_reuse_test::results_from_version_1_12;
use crate::reuse_project::{assert_ran, assert_satisfied};
use crate::template_project::{installs, Reply, TemplateProject, BOTH_MODES, STEP};

/// Leaves only what bivvy 1.12.0 would have saved for a step that passed.
fn as_saved_by_version_1_12(project: &TemplateProject) {
    let results = project.project.state_file("step-results.json");
    let earlier = results_from_version_1_12(&project.project.saved_results(), STEP);
    fs::write(results.with_file_name("results.json"), earlier.to_string()).unwrap();
    fs::remove_file(results).unwrap();
}

#[test]
fn templates_settle_after_an_upgrade_from_version_1_12() {
    for case in BOTH_MODES {
        let build: &[(&str, &[Reply<'_>])] = &[
            ("rustc", &[]),
            (
                "cargo",
                &[(
                    "build",
                    installs!("mkdir -p target/debug && touch target/debug/demo"),
                )],
            ),
        ];
        let build = TemplateProject::new(
            case,
            "cargo-build",
            "",
            &[(".gitignore", "target/\n")],
            build,
        );
        let npm = installed(&INSTALLS[0], case);
        assert_ran(&build.run(), STEP, case);
        for project in [&build, &npm] {
            as_saved_by_version_1_12(project);

            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
            assert_eq!(project.runs(), 2);
        }

        let migrated = migration_project(&MIGRATIONS[1], case);
        assert_ran(&migrated.run(), STEP, case);
        as_saved_by_version_1_12(&migrated);
        assert_satisfied(&migrated.run(), STEP, case);

        let env = TemplateProject::new(
            case,
            "env-copy",
            "",
            &[(".env.example", "PORT=1\n"), (".gitignore", ".env\n")],
            &[],
        );
        assert_ran(&env.run(), STEP, case);
        as_saved_by_version_1_12(&env);
        assert_satisfied(&env.run(), STEP, case);
    }
}

//! Tests for bivvy's own templates that are blocked, always run, or run another command.

use crate::builtin_migrations_test::MIGRATIONS;
use crate::reuse_project::{assert_ran, assert_satisfied};
use crate::template_project::{
    installs, Files, Reply, TemplateProject, Tools, BOTH_MODES, COUNT, STEP,
};

#[test]
fn templates_without_a_reliable_check_always_run() {
    let run_twice: [(&str, Files<'_>, Tools<'_>); 3] = [
        (
            "ansible-install",
            &[("requirements.yml", "roles: []\n")],
            &[
                ("ansible", &[]),
                (
                    "ansible-galaxy",
                    &[
                        ("install -r requirements.yml", COUNT),
                        ("list", "echo role"),
                    ],
                ),
            ],
        ),
        (
            "pulumi-install",
            &[("Pulumi.yaml", "name: demo\n")],
            &[("pulumi", &[("install", COUNT), ("plugin ls", "echo aws")])],
        ),
        (
            "deno-install",
            &[("deno.json", "{}\n"), ("deno.lock", "{}\n")],
            &[("deno", &[("install", COUNT)])],
        ),
    ];
    for (template, files, tools) in run_twice {
        for case in BOTH_MODES {
            println!("{template} {case:?}");
            let project = TemplateProject::new(case, template, "", files, tools);

            assert_ran(&project.run(), STEP, case);
            assert_ran(&project.run(), STEP, case);

            assert_eq!(project.runs(), 2);
        }
    }
}

#[test]
fn template_preconditions_accept_valid_setups() {
    let valid: [(&str, &str, Files<'_>, Tools<'_>); 5] = [
        (
            "rails-db",
            "",
            &[("db/migrate/1.rb", "")],
            MIGRATIONS[1].tools,
        ),
        (
            "alembic-migrate",
            "",
            &[
                ("pyproject.toml", "[tool.alembic]\n"),
                ("alembic/versions/1.py", ""),
            ],
            MIGRATIONS[2].tools,
        ),
        (
            "prisma-migrate",
            "",
            &[("schema.prisma", ""), ("prisma/migrations/1.sql", "")],
            MIGRATIONS[0].tools,
        ),
        (
            "diesel-migrate",
            "",
            &[("migrations/1.sql", "")],
            MIGRATIONS[4].tools,
        ),
        (
            "dotnet/version-bump",
            "inputs: {bump: 2.0.0}",
            &[("app.csproj", "<Version>1.0.0</Version>\n")],
            &[],
        ),
    ];
    for (template, fields, files, tools) in valid {
        println!("{template}");
        let case = BOTH_MODES[0];
        let project = TemplateProject::new(case, template, fields, files, tools);
        assert_ran(&project.run(), STEP, case);
    }
}

#[test]
fn template_preconditions_block_setups_that_cannot_work() {
    let invalid: [(&str, &str, Tools<'_>); 4] = [
        ("django-migrate", "", &[("python", &[])]),
        (
            "ansible-install",
            "",
            &[("ansible", &[]), ("ansible-galaxy", &[])],
        ),
        (
            "dotnet/version-bump",
            "inputs: {bump: 2.0.0}",
            &[("dotnet", &[])],
        ),
        (
            "ruby/version-bump",
            "inputs: {bump: patch}",
            &[("ruby", &[])],
        ),
    ];
    for (template, fields, tools) in invalid {
        println!("{template}");
        let project = TemplateProject::new(BOTH_MODES[0], template, fields, &[], tools);

        let report = project.run();

        assert_eq!(report.exit_code, Some(6), "{}", report.stderr);
        assert_eq!(report.step(STEP)["ran"], false);
    }
}

const RELEASE_BUILD: &[Reply<'static>] = &[(
    "build --release",
    installs!("mkdir -p target/release && touch target/release/demo"),
)];

#[test]
fn project_command_is_judged_by_the_template_checks_until_it_has_its_own() {
    for case in BOTH_MODES {
        let files = [(".gitignore", "target/\n")];
        let tools: Tools<'_> = &[("rustc", &[]), ("cargo", RELEASE_BUILD)];
        let command = "command: cargo build --release";
        let kept = TemplateProject::new(case, "cargo-build", command, &files, tools);
        assert_ran(&kept.run(), STEP, case);
        assert_ran(&kept.run(), STEP, case);

        let fields = format!("{command}\nchecks: [{{type: presence, target: target/release, kind: file}}, {{type: change, target: .}}]");
        let replaced = TemplateProject::new(case, "cargo-build", &fields, &files, tools);
        assert_ran(&replaced.run(), STEP, case);
        assert_satisfied(&replaced.run(), STEP, case);
    }
}

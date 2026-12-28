//! Tests that run bivvy's own database migration templates.

use std::fs;

use crate::reuse_project::{assert_ran, assert_satisfied, Case};
use crate::template_project::{Reply, TemplateProject, BOTH_MODES, NODE, STEP};

pub struct Migration {
    template: &'static str,
    folder: &'static str,
    schema: &'static [&'static str],
    pub tools: &'static [(&'static str, &'static [Reply<'static>])],
}

macro_rules! migrate {
    ($folder:literal) => {
        concat!(
            "printf 'run\\n' >> '{outside}step.count'; cat ",
            $folder,
            "/* > '{outside}database'"
        )
    };
}

macro_rules! is_migrated {
    ($folder:literal) => {
        concat!("cat ", $folder, "/* | cmp -s - '{outside}database'")
    };
}

pub const MIGRATIONS: [Migration; 5] = [
    Migration {
        template: "prisma-migrate",
        folder: "prisma/migrations",
        schema: &["prisma/schema.prisma"],
        tools: &[NODE, ("npx", &[("prisma migrate dev", migrate!("prisma/migrations")), ("prisma migrate status", is_migrated!("prisma/migrations"))])],
    },
    Migration {
        template: "rails-db",
        folder: "db/migrate",
        schema: &[],
        tools: &[("ruby", &[]), ("bundle", &[("exec rails db:prepare", migrate!("db/migrate")), ("exec rails db:abort_if_pending_migrations", is_migrated!("db/migrate"))])],
    },
    Migration {
        template: "alembic-migrate",
        folder: "alembic/versions",
        schema: &[],
        tools: &[("python3", &[]), ("alembic", &[("upgrade head", migrate!("alembic/versions")), ("current --check-heads", is_migrated!("alembic/versions"))])],
    },
    Migration {
        template: "django-migrate",
        folder: "shop/migrations",
        schema: &[],
        tools: &[("python", &[("manage.py migrate", migrate!("shop/migrations")), ("manage.py migrate --check", is_migrated!("shop/migrations"))])],
    },
    Migration {
        template: "diesel-migrate",
        folder: "migrations",
        schema: &[],
        tools: &[("diesel", &[("setup", "true"), ("migration run", migrate!("migrations")), ("migration pending", "if cat migrations/* | cmp -s - '{outside}database'; then echo false; else echo true; fi")])],
    },
];

pub fn migration_project(migration: &Migration, case: Case) -> TemplateProject {
    let first = format!("{}/1_first.txt", migration.folder);
    let mut files = vec![
        (first.as_str(), "first\n"),
        ("manage.py", ""),
        ("diesel.toml", ""),
        ("alembic.ini", ""),
        ("config/database.yml", ""),
    ];
    files.extend(migration.schema.iter().map(|path| (*path, "first\n")));
    TemplateProject::new(case, migration.template, "", &files, migration.tools)
}

#[test]
fn migration_templates_follow_the_state_of_the_database() {
    for migration in &MIGRATIONS {
        for case in BOTH_MODES {
            println!("{} {case:?}", migration.template);
            let project = migration_project(migration, case);
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            project.project.clear_flag("database");
            assert_ran(&project.run(), STEP, case);

            fs::write(
                project.project.outside("database"),
                "restored from an old copy",
            )
            .unwrap();
            assert_ran(&project.run(), STEP, case);

            project.edit(&format!("{}/2_second.txt", migration.folder), "second\n");
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            for path in migration.schema {
                project.edit(path, "second\n");
                assert_ran(&project.run(), STEP, case);
                assert_satisfied(&project.run(), STEP, case);
            }
        }
    }
}

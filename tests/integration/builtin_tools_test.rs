//! Tests that run bivvy's own templates for tools, services and project settings.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::reuse_project::{assert_ran, assert_satisfied, Case, ALL_CASES};
use crate::template_project::{
    remembers, still_installed, Reply, TemplateProject, BOTH_MODES, COUNT, NODE, STEP,
};

#[test]
fn env_copy_skips_when_the_env_file_exists() {
    for case in BOTH_MODES {
        let files = [(".env.example", "PORT=1\n"), (".gitignore", ".env\n")];
        let project = TemplateProject::new(case, "env-copy", "", &files, &[]);

        assert_ran(&project.run(), STEP, case);
        assert_eq!(project.project.read(".env"), "PORT=1\n");
        assert_satisfied(&project.run(), STEP, case);

        project.edit(".env.example", "PORT=2\n");
        assert_satisfied(&project.run(), STEP, case);
        assert_eq!(project.project.read(".env"), "PORT=1\n");

        project.remove(".env");
        assert_ran(&project.run(), STEP, case);

        let existing = TemplateProject::new(case, "env-copy", "", &files, &[]);
        existing.edit(".env", "PORT=9\n");
        assert_satisfied(&existing.run(), STEP, case);
        assert_eq!(existing.project.read(".env"), "PORT=9\n");
    }
}

fn laravel(case: Case) -> TemplateProject {
    let generate = format!("{COUNT}; sed 's/^APP_KEY=.*/APP_KEY=base64:generated/' .env > .env.new && mv .env.new .env");
    TemplateProject::new(
        case,
        "laravel-setup",
        "",
        &[
            (".env.example", "APP_NAME=demo\nAPP_KEY=\n"),
            (".gitignore", ".env\n"),
        ],
        &[(
            "php",
            &[
                ("artisan key:generate --force", generate.as_str()),
                ("artisan key:generate", generate.as_str()),
            ],
        )],
    )
}

#[test]
fn laravel_setup_never_replaces_an_existing_app_key() {
    for case in BOTH_MODES {
        for key in [
            "APP_KEY=base64:mine",
            "APP_KEY=\"base64:mine\"",
            "APP_KEY='base64:mine'",
        ] {
            let project = laravel(case);
            let env = format!("APP_NAME=demo\n{key}\n");
            project.edit(".env", &env);

            assert_satisfied(&project.run(), STEP, case);
            assert_ran(&project.run_with(&["--force", STEP], &[]), STEP, case);

            assert_eq!(project.project.read(".env"), env);
            assert_eq!(project.runs(), 0);
        }
    }
}

#[test]
fn laravel_setup_generates_a_missing_app_key_once() {
    for case in BOTH_MODES {
        for env in [
            None,
            Some("APP_KEY=\n"),
            Some("APP_KEY=\"\"\n"),
            Some("APP_KEY=   \n"),
        ] {
            println!("{env:?} {case:?}");
            let project = laravel(case);
            if let Some(env) = env {
                project.edit(".env", env);
            }

            assert_ran(&project.run(), STEP, case);
            assert!(project
                .project
                .read(".env")
                .contains("APP_KEY=base64:generated"));
            assert_satisfied(&project.run(), STEP, case);
            assert_eq!(project.runs(), 1);
        }
    }
}

struct Tool {
    template: &'static str,
    pin: &'static str,
    content: [&'static str; 2],
    tools: &'static [(&'static str, &'static [Reply<'static>])],
}

const TOOLS: [Tool; 7] = [
    Tool {
        template: "nvm-node",
        pin: ".nvmrc",
        content: ["20\n", "22\n"],
        tools: &[
            ("node", &[]),
            (
                "nvm",
                &[
                    ("install", remembers!(".nvmrc")),
                    ("which", still_installed!(".nvmrc")),
                ],
            ),
        ],
    },
    Tool {
        template: "pyenv-python",
        pin: ".python-version",
        content: ["3.12.0\n", "3.13.0\n"],
        tools: &[(
            "pyenv",
            &[
                ("install --skip-existing", remembers!(".python-version")),
                ("version", still_installed!(".python-version")),
            ],
        )],
    },
    Tool {
        template: "rbenv-ruby",
        pin: ".ruby-version",
        content: ["3.3.0\n", "3.4.0\n"],
        tools: &[(
            "rbenv",
            &[
                ("install --skip-existing", remembers!(".ruby-version")),
                ("version", still_installed!(".ruby-version")),
            ],
        )],
    },
    Tool {
        template: "mise-tools",
        pin: "mise.toml",
        content: ["[tools]\nnode = \"20\"\n", "[tools]\nnode = \"22\"\n"],
        tools: &[(
            "mise",
            &[
                ("install", remembers!("mise.toml")),
                ("install --dry-run-code", still_installed!("mise.toml")),
                ("current", "echo 'node 18'"),
            ],
        )],
    },
    Tool {
        template: "asdf-tools",
        pin: ".tool-versions",
        content: ["# tools\n\nnodejs 20.0.0\n", "nodejs 22.0.0\n"],
        tools: &[(
            "asdf",
            &[
                ("install", remembers!(".tool-versions")),
                ("where nodejs", still_installed!(".tool-versions")),
                ("current", "echo 'nodejs 18.0.0'"),
            ],
        )],
    },
    Tool {
        template: "fnm-setup",
        pin: ".nvmrc",
        content: ["20\n", "22\n"],
        tools: &[(
            "fnm",
            &[
                ("install", remembers!(".nvmrc")),
                ("use", "true"),
                ("exec node --version", still_installed!(".nvmrc")),
                ("current", "echo v18.0.0"),
            ],
        )],
    },
    Tool {
        template: "fnm-node",
        pin: ".nvmrc",
        content: ["20\n", "22\n"],
        tools: &[(
            "fnm",
            &[
                ("install", remembers!(".nvmrc")),
                ("use", "true"),
                ("exec node --version", still_installed!(".nvmrc")),
                ("current", "echo v18.0.0"),
            ],
        )],
    },
];

#[test]
fn tool_templates_declare_satisfaction() {
    for tool in &TOOLS {
        for case in BOTH_MODES {
            println!("{} {case:?}", tool.template);
            let project = TemplateProject::new(
                case,
                tool.template,
                "",
                &[(tool.pin, tool.content[0])],
                tool.tools,
            );
            let nvm = project.project.home.join(".nvm");
            fs::create_dir_all(&nvm).unwrap();
            fs::write(nvm.join("nvm.sh"), "nvm() { command nvm \"$@\"; }\n").unwrap();

            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            project.edit(tool.pin, tool.content[1]);
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            project.project.clear_flag("installed");
            assert_ran(&project.run(), STEP, case);
        }
    }
}

#[test]
fn volta_templates_need_a_node_that_volta_manages() {
    let which = "if [ -f '{outside}installed' ]; then echo /home/demo/.volta/tools/image/node/20.0.0/bin/node; else echo /usr/local/bin/node; fi";
    let install = "printf 'run\\n' >> '{outside}step.count'; touch '{outside}installed'";
    for template in ["volta-setup", "volta-node"] {
        for case in BOTH_MODES {
            println!("{template} {case:?}");
            let project = TemplateProject::new(
                case,
                template,
                "",
                &[("package.json", "{\"volta\": {\"node\": \"20.0.0\"}}\n")],
                &[
                    NODE,
                    ("volta", &[("install node", install), ("which node", which)]),
                ],
            );

            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            project.project.clear_flag("installed");
            assert_ran(&project.run(), STEP, case);
            assert_eq!(project.runs(), 2);
        }
    }
}

#[test]
fn compose_template_runs_while_a_service_is_down() {
    let docker: &[Reply<'_>] = &[
        (
            "compose up -d",
            "printf 'run\\n' >> '{outside}step.count'; printf 'db running 0\\nweb running 0\\nmigrate exited 0\\n' > '{outside}states'",
        ),
        ("compose config", "cat compose.yml"),
        ("compose config --services", "printf 'web\\ndb\\nmigrate\\n'"),
        (
            "compose ps --all --format {{.Service}} {{.State}} {{.ExitCode}}",
            "cat '{outside}states' 2>/dev/null || true",
        ),
    ];
    let services = "services:\n  db:\n    image: db\n  migrate:\n    image: app\n  web:\n    depends_on:\n      migrate:\n        condition: service_completed_successfully\n        required: true\n";
    for case in BOTH_MODES {
        let project = TemplateProject::new(
            case,
            "docker-compose-up",
            "",
            &[("compose.yml", services)],
            &[("docker", docker)],
        );
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);

        for states in [
            "",
            "web running 0\nmigrate exited 0\n",
            "db running 0\nweb exited 0\nmigrate exited 0\n",
            "db running 0\nweb running 0\nmigrate exited 1\n",
            "db running 0\nweb running 0\n",
        ] {
            println!("{states:?} {case:?}");
            fs::write(project.project.outside("states"), states).unwrap();
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
        }

        project.edit("compose.yml", &format!("{services}# changed\n"));
        assert_ran(&project.run(), STEP, case);
    }
}

#[test]
fn pre_commit_template_finds_its_hook_in_every_worktree() {
    let install = "printf 'run\\n' >> '{outside}step.count'; hooks=$(git rev-parse --git-path hooks); mkdir -p \"$hooks\"; echo '# File generated by pre-commit' > \"$hooks/pre-commit\"";
    for case in BOTH_MODES {
        let project = TemplateProject::new(
            case,
            "pre-commit-install",
            "",
            &[(".pre-commit-config.yaml", "repos: []\n")],
            &[("pre-commit", &[("install", install)])],
        );
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);

        project.edit(".git/hooks/pre-commit", "another tool's hook\n");
        assert_ran(&project.run(), STEP, case);

        let worktree = project.project.add_worktree("feature");
        project.run_in(&worktree);
        assert_satisfied(&project.run_in(&worktree), STEP, case);
    }
}

macro_rules! brew_replies {
    ($package:literal) => {
        &[
            (
                concat!("install ", $package),
                "printf 'run\\n' >> '{outside}step.count'; touch '{outside}installed'",
            ),
            (
                concat!("list --versions ", $package),
                "test -f '{outside}installed'",
            ),
        ]
    };
}

const BREW_PACKAGES: [(&str, &str, &[Reply<'static>]); 6] = [
    ("elixir", "elixir", brew_replies!("elixir")),
    ("go", "go", brew_replies!("go")),
    ("node", "node", brew_replies!("node")),
    ("php", "php", brew_replies!("php")),
    ("python", "python3", brew_replies!("python")),
    ("ruby", "ruby", brew_replies!("ruby")),
];

#[test]
fn brew_templates_install_beside_a_version_from_elsewhere() {
    for (package, program, brew) in BREW_PACKAGES {
        for case in BOTH_MODES {
            println!("{package} {case:?}");
            let project = TemplateProject::new(
                case,
                &format!("brew-{package}"),
                "",
                &[],
                &[(program, &[]), ("brew", brew)],
            );
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
            project.project.clear_flag("installed");
            assert_ran(&project.run(), STEP, case);
        }
    }
}

macro_rules! only_for_version_files_of {
    ($tool:literal, $command:literal) => {
        concat!(
            "if [ \"$MISE_IDIOMATIC_VERSION_FILE_ENABLE_TOOLS\" != ",
            $tool,
            " ]; then echo /another/version; else ",
            $command,
            "; fi"
        )
    };
}

macro_rules! mise_replies {
    ($tool:literal) => {
        &[
            (
                concat!("install ", $tool),
                only_for_version_files_of!(
                    $tool,
                    "printf 'run\\n' >> '{outside}step.count'; touch '{outside}installed'"
                ),
            ),
            (
                concat!("where ", $tool),
                only_for_version_files_of!($tool, "test -f '{outside}installed'"),
            ),
        ]
    };
}

const MISE_LANGUAGES: [(&str, &str, &[Reply<'static>]); 3] = [
    ("mise-ruby", ".ruby-version", mise_replies!("ruby")),
    ("mise-node", ".nvmrc", mise_replies!("node")),
    ("mise-python", ".python-version", mise_replies!("python")),
];

#[test]
fn mise_templates_use_the_version_file_of_the_project() {
    for (template, version_file, mise) in MISE_LANGUAGES {
        for case in BOTH_MODES {
            println!("{template} {case:?}");
            let project = TemplateProject::new(
                case,
                template,
                "",
                &[(version_file, "3.2.2\n")],
                &[("mise", mise)],
            );
            assert_ran(&project.run(), STEP, case);
            assert_eq!(project.runs(), 1);
            assert_satisfied(&project.run(), STEP, case);
        }
    }
}

fn add_program(folder: &Path, name: &str, script: &str) {
    fs::create_dir_all(folder).unwrap();
    let program = folder.join(name);
    fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn install_templates_find_a_tool_in_its_normal_folder() {
    for (template, folder, program) in [
        ("rust-install", ".cargo/bin", "rustc"),
        ("mise-install", ".local/bin", "mise"),
        ("brew-install", "homebrew/bin", "brew"),
        (
            "postgres-install",
            "homebrew/opt/postgresql@16/bin",
            "pg_isready",
        ),
    ] {
        for case in ALL_CASES {
            println!("{template} {case:?}");
            let project = TemplateProject::new(case, template, "", &[], &[("curl", &[])]);
            let home = &project.project.home;
            add_program(&home.join("homebrew/bin"), "brew", "exit 0");
            add_program(&home.join(folder), program, "exit 0");
            let prefix = home.join("homebrew");
            let variables = [("HOMEBREW_PREFIX", prefix.to_str().unwrap())];

            assert_satisfied(&project.run_with(&[], &variables), STEP, case);
        }
    }
}

#[test]
fn installed_docker_that_cannot_be_used_is_not_installed_again() {
    let refused = "echo 'permission denied while trying to connect to the docker API' >&2; exit 1";
    for case in BOTH_MODES {
        let project = TemplateProject::new(
            case,
            "docker-install",
            "",
            &[],
            &[("curl", &[]), ("docker", &[("info", refused)])],
        );

        assert_satisfied(&project.run(), STEP, case);
    }
}

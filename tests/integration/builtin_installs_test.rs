//! Tests that run bivvy's own dependency install templates.

use crate::reuse_project::{assert_ran, assert_satisfied, Case};
use crate::template_project::{
    installs, remembers, still_installed, Reply, TemplateProject, BOTH_MODES, NODE, STEP,
};

/// What shows that an install is still there.
pub enum Proof {
    /// A path in the project the tool writes.
    Path(&'static str),
    /// The tool itself says so.
    Tool,
}

pub struct Install {
    pub template: &'static str,
    /// Every file that decides what is installed.
    pub relevant: &'static [&'static str],
    tools: &'static [(&'static str, &'static [Reply<'static>])],
    proof: Proof,
}

pub const INSTALLS: [Install; 22] = [
    Install {
        template: "npm-install",
        relevant: &["package.json", "package-lock.json", "npm-shrinkwrap.json", ".npmrc", "packages/a/package.json"],
        tools: &[NODE, ("npm", &[("install", installs!("mkdir -p node_modules"))])],
        proof: Proof::Path("node_modules"),
    },
    Install {
        template: "pnpm-install",
        relevant: &["package.json", "pnpm-lock.yaml", "pnpm-workspace.yaml", ".npmrc", ".pnpmfile.cjs", "packages/a/package.json"],
        tools: &[NODE, ("pnpm", &[("install", installs!("mkdir -p node_modules"))])],
        proof: Proof::Path("node_modules"),
    },
    Install {
        template: "yarn-install",
        relevant: &["package.json", "yarn.lock", ".yarnrc", ".yarnrc.yml", ".npmrc", "packages/a/package.json"],
        tools: &[NODE, ("yarn", &[("install", installs!("touch .pnp.cjs")), ("check --verify-tree", "exit 1")])],
        proof: Proof::Path(".pnp.cjs"),
    },
    Install {
        template: "yarn-install",
        relevant: &["package.json", "yarn.lock", ".yarnrc", ".yarnrc.yml", ".npmrc", "packages/a/package.json"],
        tools: &[NODE, ("yarn", &[("install", installs!("mkdir -p node_modules"))])],
        proof: Proof::Path("node_modules"),
    },
    Install {
        template: "bun-install",
        relevant: &["package.json", "bun.lock", "bun.lockb", "bunfig.toml", ".npmrc", "packages/a/package.json"],
        tools: &[NODE, ("bun", &[("install", installs!("mkdir -p node_modules"))])],
        proof: Proof::Path("node_modules"),
    },
    Install {
        template: "lerna-bootstrap",
        relevant: &["lerna.json", "package.json", "package-lock.json", "packages/a/package.json"],
        tools: &[NODE, ("npx", &[("lerna bootstrap", installs!("mkdir -p node_modules")), ("lerna list", "echo a")])],
        proof: Proof::Path("node_modules"),
    },
    Install {
        template: "composer-install",
        relevant: &["composer.json", "composer.lock"],
        tools: &[("php", &[]), ("composer", &[("install", installs!("mkdir -p vendor && touch vendor/autoload.php"))])],
        proof: Proof::Path("vendor/autoload.php"),
    },
    Install {
        template: "poetry-install",
        relevant: &["pyproject.toml", "poetry.lock", "poetry.toml"],
        tools: &[("python3", &[]), ("poetry", &[("install", installs!("touch '{outside}installed'")), ("env info --path", "test -f '{outside}installed'"), ("check", "true")])],
        proof: Proof::Tool,
    },
    Install {
        template: "uv-sync",
        relevant: &["pyproject.toml", "uv.lock", "uv.toml", ".python-version", "packages/a/pyproject.toml"],
        tools: &[("python3", &[]), ("uv", &[("sync", remembers!("pyproject.toml uv.lock uv.toml .python-version packages/a/pyproject.toml")), ("sync --check", still_installed!("pyproject.toml uv.lock uv.toml .python-version packages/a/pyproject.toml"))])],
        proof: Proof::Tool,
    },
    Install {
        template: "pip-install",
        relevant: &["requirements.txt", "requirements/base.txt", "constraints.txt"],
        tools: &[("python3", &[]), ("pip", &[("install -r requirements.txt", remembers!("requirements.txt requirements/base.txt constraints.txt")), ("install --dry-run --no-index -r requirements.txt", concat!("if ", still_installed!("requirements.txt requirements/base.txt constraints.txt"), "; then echo 'Requirement already satisfied: demo'; else echo 'Would install demo-1.0'; fi")), ("check", "true")])],
        proof: Proof::Tool,
    },
    Install {
        template: "bundle-install",
        relevant: &["Gemfile", "Gemfile.lock", ".ruby-version", "demo.gemspec"],
        tools: &[("ruby", &[]), ("bundle", &[("install", remembers!("Gemfile Gemfile.lock .ruby-version demo.gemspec")), ("check", still_installed!("Gemfile Gemfile.lock .ruby-version demo.gemspec"))])],
        proof: Proof::Tool,
    },
    Install {
        template: "brew-bundle",
        relevant: &["Brewfile"],
        tools: &[("brew", &[("bundle install", remembers!("Brewfile")), ("bundle check", still_installed!("Brewfile"))])],
        proof: Proof::Tool,
    },
    Install {
        template: "go-mod-download",
        relevant: &["go.mod", "go.sum", "go.work", "tools/go.mod"],
        tools: &[("go", &[("mod download", "if [ \"$GOPROXY\" = off ]; then cat go.mod go.sum go.work tools/go.mod | cmp -s - '{outside}installed'; else printf 'run\\n' >> '{outside}step.count'; cat go.mod go.sum go.work tools/go.mod > '{outside}installed'; fi"), ("mod verify", "true")])],
        proof: Proof::Tool,
    },
    Install {
        template: "maven-resolve",
        relevant: &["pom.xml", "module/pom.xml", ".mvn/maven.config"],
        tools: &[("mvn", &[("dependency:resolve", remembers!("pom.xml module/pom.xml .mvn/maven.config")), ("-o -q dependency:resolve", still_installed!("pom.xml module/pom.xml .mvn/maven.config"))])],
        proof: Proof::Tool,
    },
    Install {
        template: "gradle-deps",
        relevant: &["build.gradle.kts", "settings.gradle.kts", "gradle.properties", "gradle/libs.versions.toml", "app/build.gradle"],
        tools: &[("java", &[]), ("./gradlew", &[("dependencies", installs!("mkdir -p .gradle"))])],
        proof: Proof::Path(".gradle"),
    },
    Install {
        template: "mix-deps-get",
        relevant: &["mix.exs", "mix.lock", "apps/a/mix.exs"],
        tools: &[("elixir", &[]), ("mix", &[("deps.get", installs!("mkdir -p deps"))])],
        proof: Proof::Path("deps"),
    },
    Install {
        template: "dart-pub-get",
        relevant: &["pubspec.yaml", "pubspec.lock", "pubspec_overrides.yaml", "packages/a/pubspec.yaml"],
        tools: &[("dart", &[("pub get", installs!("mkdir -p .dart_tool && touch .dart_tool/package_config.json"))])],
        proof: Proof::Path(".dart_tool/package_config.json"),
    },
    Install {
        template: "flutter-pub-get",
        relevant: &["pubspec.yaml", "pubspec.lock", "pubspec_overrides.yaml", "packages/a/pubspec.yaml"],
        tools: &[("flutter", &[("pub get", installs!("mkdir -p .dart_tool && touch .dart_tool/package_config.json"))])],
        proof: Proof::Path(".dart_tool/package_config.json"),
    },
    Install {
        template: "swift-resolve",
        relevant: &["Package.swift", "Package.resolved"],
        tools: &[("swift", &[("package resolve", installs!("mkdir -p .build"))])],
        proof: Proof::Path(".build"),
    },
    Install {
        template: "terraform-init",
        relevant: &["main.tf", ".terraform.lock.hcl", "extra.tf.json", "modules/a/main.tf"],
        tools: &[("terraform", &[("init", installs!("mkdir -p .terraform"))])],
        proof: Proof::Path(".terraform"),
    },
    Install {
        template: "helm-deps",
        relevant: &["Chart.yaml", "Chart.lock"],
        tools: &[("helm", &[("dependency update", installs!("mkdir -p charts && touch charts/demo-1.0.0.tgz")), ("dependency list", "printf 'NAME\tVERSION\tREPOSITORY\tSTATUS\n'; if [ -f charts/demo-1.0.0.tgz ]; then printf 'demo\t1.0.0\thttps://example.test\tok\n\n'; else printf 'demo\t1.0.0\thttps://example.test\tmissing\n\n'; fi; echo 'WARNING: \"charts/old.tgz\" is not in Chart.yaml.'")])],
        proof: Proof::Path("charts"),
    },
    Install {
        template: "dotnet-restore",
        relevant: &["app.csproj", "lib/lib.csproj", "demo.sln", "Directory.Build.props", "Directory.Packages.props", "global.json", "nuget.config", "lib/packages.lock.json"],
        tools: &[("dotnet", &[("restore", installs!("mkdir -p obj && touch obj/project.assets.json"))])],
        proof: Proof::Path("obj/project.assets.json"),
    },
];

pub fn installed(install: &Install, case: Case) -> TemplateProject {
    let mut files: Vec<(&str, &str)> = install
        .relevant
        .iter()
        .map(|path| (*path, "first\n"))
        .collect();
    files.push((
        ".gitignore",
        "node_modules/\nvendor/\ndeps/\n.pnp.cjs\n.dart_tool/\n.build/\n.terraform/\n.gradle/\nobj/\n",
    ));
    let project = TemplateProject::new(case, install.template, "", &files, install.tools);
    assert_ran(&project.run(), STEP, case);
    assert_satisfied(&project.run(), STEP, case);
    project
}

#[test]
fn install_templates_run_only_for_relevant_changes() {
    let case = BOTH_MODES[0];
    for install in &INSTALLS {
        println!("{}", install.template);
        let project = installed(install, case);

        project.edit("README.md", "unrelated");
        assert_satisfied(&project.run(), STEP, case);

        for path in install.relevant {
            println!("  {path}");
            project.edit(path, "second\n");
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
        }
    }
}

#[test]
fn install_templates_run_when_the_install_is_gone() {
    for install in &INSTALLS {
        for case in BOTH_MODES {
            println!("{} {case:?}", install.template);
            let project = installed(install, case);

            match install.proof {
                Proof::Path(path) => project.remove(path),
                Proof::Tool => project.project.clear_flag("installed"),
            }
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            if let Proof::Path(_) = install.proof {
                let worktree = project.project.add_worktree("feature");
                assert_ran(&project.run_in(&worktree), STEP, case);
                assert_satisfied(&project.run_in(&worktree), STEP, case);
            }
        }
    }
}

#[test]
fn install_templates_reinstall_after_switching_branches_and_back() {
    for install in &INSTALLS {
        for case in BOTH_MODES {
            println!("{} {case:?}", install.template);
            let project = installed(install, case);
            project.project.git(&["checkout", "-b", "feature"]);
            project.edit(install.relevant[0], "second\n");
            project.commit("Change a dependency");
            assert_ran(&project.run(), STEP, case);

            project.project.git(&["checkout", "main"]);

            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);
            assert_eq!(project.runs(), 3);
        }
    }
}

#[test]
fn pip_template_runs_when_pip_cannot_find_a_package_offline() {
    let missing = "test -f '{outside}installed' || { echo 'ERROR: No matching distribution found for demo'; exit 1; }";
    for case in BOTH_MODES {
        let project = TemplateProject::new(
            case,
            "pip-install",
            "",
            &[("requirements.txt", "demo\n")],
            &[
                ("python3", &[]),
                (
                    "pip",
                    &[
                        (
                            "install -r requirements.txt",
                            remembers!("requirements.txt"),
                        ),
                        ("install --dry-run --no-index -r requirements.txt", missing),
                    ],
                ),
            ],
        );
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);
        project.project.clear_flag("installed");
        assert_ran(&project.run(), STEP, case);
    }
}

#[test]
fn dotnet_template_finds_every_project_that_is_not_restored() {
    let restore = "printf 'run\\n' >> '{outside}step.count'; for project in $(cat RESTORED); do mkdir -p $(dirname $project)/obj; touch $(dirname $project)/obj/project.assets.json; done";
    let layouts: [&[&str]; 3] = [
        &["demo.csproj"],
        &["src/App/App.csproj"],
        &["src/App/App.csproj", "lib/Shared/Shared.fsproj"],
    ];
    for case in BOTH_MODES {
        for projects in layouts {
            println!("{projects:?} {case:?}");
            let solution: String = projects
                .iter()
                .map(|path| {
                    format!(
                        "Project(\"{{A}}\") = \"P\", \"{}\", \"{{B}}\"\r\n",
                        path.replace('/', "\\")
                    )
                })
                .collect();
            let restored = projects.join("\n");
            let mut files = vec![
                (".gitignore", "obj/\n"),
                ("RESTORED", restored.as_str()),
                ("tools/Unused/Unused.csproj", ""),
            ];
            files.extend(projects.iter().map(|path| (*path, "")));
            if projects != ["demo.csproj"] {
                files.push(("demo.sln", solution.as_str()));
            }
            let project = TemplateProject::new(
                case,
                "dotnet-restore",
                "",
                &files,
                &[("dotnet", &[("restore", restore)])],
            );
            assert_ran(&project.run(), STEP, case);
            assert_satisfied(&project.run(), STEP, case);

            for path in projects {
                let folder = path.rsplit_once('/').map_or(".", |(folder, _)| folder);
                project.remove(&format!("{folder}/obj"));
                assert_ran(&project.run(), STEP, case);
                assert_satisfied(&project.run(), STEP, case);
            }
        }
    }
}

#[test]
fn dotnet_template_settles_with_a_shared_artifacts_folder() {
    let restore =
        installs!("mkdir -p artifacts/obj/App && touch artifacts/obj/App/project.assets.json");
    for case in BOTH_MODES {
        let project = TemplateProject::new(
            case,
            "dotnet-restore",
            "",
            &[
                (".gitignore", "artifacts/\n"),
                (
                    "App.slnx",
                    "<Solution><Project Path=\"src/App/App.csproj\" /></Solution>\n",
                ),
                ("src/App/App.csproj", ""),
            ],
            &[("dotnet", &[("restore", restore)])],
        );
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);
        project.remove("artifacts");
        assert_ran(&project.run(), STEP, case);
        assert_satisfied(&project.run(), STEP, case);
    }
}

#[test]
fn npm_template_settles_after_npm_writes_its_lock_file() {
    for case in BOTH_MODES {
        let install = "printf 'run\\n' >> '{outside}step.count'; mkdir -p node_modules; echo resolved > package-lock.json";
        let project = TemplateProject::new(
            case,
            "npm-install",
            "",
            &[("package.json", "{}\n")],
            &[NODE, ("npm", &[("install", install)])],
        );

        assert_ran(&project.run(), STEP, case);
        project.run();
        assert_satisfied(&project.run(), STEP, case);
        assert!(project.runs() <= 2, "{} runs", project.runs());
    }
}

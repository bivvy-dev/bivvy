//! Tests that run bivvy's own version bump templates and read the version they write.

use std::fs;

use crate::reuse_project::assert_ran;
use crate::template_project::{shells, TemplateProject, Tools, BOTH_MODES, NODE, STEP};

struct Bump {
    language: &'static str,
    file: &'static str,
    content: &'static str,
    tools: Tools<'static>,
}

const RESULTS: [(&str, &str); 4] = [
    ("patch", "1.2.4"),
    ("minor", "1.3.0"),
    ("major", "2.0.0"),
    ("4.5.6", "4.5.6"),
];

macro_rules! writes {
    ($version:literal, $file:literal) => {
        concat!(
            "sed 's/1\\.2\\.3/",
            $version,
            "/' ",
            $file,
            " > '{outside}new' && cat '{outside}new' > ",
            $file
        )
    };
}

const CSPROJ: &str = "<Project>\n  <PropertyGroup>\n    <TargetFramework>net8.0</TargetFramework>\n    <Version>1.2.3</Version>\n  </PropertyGroup>\n</Project>\n";
const CSPROJ_WITHOUT_VERSION: &str =
    "<Project>\n  <PropertyGroup>\n    <Nullable>enable</Nullable>\n  </PropertyGroup>\n  <PropertyGroup>\n  </PropertyGroup>\n</Project>\n";
const MIX: &str = "defmodule Demo.MixProject do\n  def project do\n    [\n      app: :demo,\n      version: \"1.2.3\",\n      elixir: \"~> 1.15\"\n    ]\n  end\nend\n";
const MIX_ATTRIBUTE: &str = "defmodule Demo.MixProject do\n  @version \"1.2.3\"\n  def project, do: [app: :demo, version: @version]\nend\n";
const GRADLE: &str =
    "plugins {\n    kotlin(\"jvm\") version \"2.0.0\"\n}\ngroup = \"demo\"\nversion = \"1.2.3\"\n";
const COMPOSER: &str = "{\n    \"name\": \"demo/app\",\n    \"version\": \"1.2.3\",\n    \"require\": {\"php\": \">=8.2\"}\n}\n";

const BUMPS: [Bump; 12] = [
    Bump {
        language: "dotnet",
        file: "app.csproj",
        content: CSPROJ,
        tools: &[],
    },
    Bump {
        language: "elixir",
        file: "mix.exs",
        content: MIX,
        tools: &[("elixir", &[])],
    },
    Bump {
        language: "elixir",
        file: "mix.exs",
        content: MIX_ATTRIBUTE,
        tools: &[("elixir", &[])],
    },
    Bump {
        language: "kotlin",
        file: "build.gradle.kts",
        content: GRADLE,
        tools: &[],
    },
    Bump {
        language: "kotlin",
        file: "gradle.properties",
        content: "kotlin.code.style=official\nversion=1.2.3\n",
        tools: &[],
    },
    Bump {
        language: "php",
        file: "composer.json",
        content: COMPOSER,
        tools: &[("php", &[])],
    },
    Bump {
        language: "java",
        file: "pom.xml",
        content: "<version>1.2.3</version>\n",
        tools: &[(
            "mvn",
            &[
                (
                    "-q help:evaluate -Dexpression=project.version -DforceStdout",
                    "sed -n 's/<version>\\(.*\\)<.version>/\\1/p' pom.xml",
                ),
                (
                    "versions:set -DnewVersion=1.2.4 -DgenerateBackupPoms=false",
                    writes!("1.2.4", "pom.xml"),
                ),
                (
                    "versions:set -DnewVersion=1.3.0 -DgenerateBackupPoms=false",
                    writes!("1.3.0", "pom.xml"),
                ),
                (
                    "versions:set -DnewVersion=2.0.0 -DgenerateBackupPoms=false",
                    writes!("2.0.0", "pom.xml"),
                ),
                (
                    "versions:set -DnewVersion=4.5.6 -DgenerateBackupPoms=false",
                    writes!("4.5.6", "pom.xml"),
                ),
            ],
        )],
    },
    Bump {
        language: "node",
        file: "package.json",
        content: "{\"version\": \"1.2.3\"}\n",
        tools: &[
            NODE,
            (
                "npm",
                &[
                    (
                        "version patch --no-git-tag-version",
                        writes!("1.2.4", "package.json"),
                    ),
                    (
                        "version minor --no-git-tag-version",
                        writes!("1.3.0", "package.json"),
                    ),
                    (
                        "version major --no-git-tag-version",
                        writes!("2.0.0", "package.json"),
                    ),
                    (
                        "version 4.5.6 --no-git-tag-version",
                        writes!("4.5.6", "package.json"),
                    ),
                ],
            ),
        ],
    },
    Bump {
        language: "python",
        file: "pyproject.toml",
        content: "version = \"1.2.3\"\n",
        tools: &[
            ("python3", &[]),
            (
                "bump-my-version",
                &[
                    (
                        "bump patch --no-commit --no-tag",
                        writes!("1.2.4", "pyproject.toml"),
                    ),
                    (
                        "bump minor --no-commit --no-tag",
                        writes!("1.3.0", "pyproject.toml"),
                    ),
                    (
                        "bump major --no-commit --no-tag",
                        writes!("2.0.0", "pyproject.toml"),
                    ),
                    (
                        "bump --new-version 4.5.6 --no-commit --no-tag",
                        writes!("4.5.6", "pyproject.toml"),
                    ),
                ],
            ),
        ],
    },
    Bump {
        language: "ruby",
        file: "VERSION",
        content: "1.2.3\n",
        tools: &[
            ("ruby", &[]),
            (
                "bump",
                &[
                    ("patch --no-commit", writes!("1.2.4", "VERSION")),
                    ("minor --no-commit", writes!("1.3.0", "VERSION")),
                    ("major --no-commit", writes!("2.0.0", "VERSION")),
                    ("set 4.5.6 --no-commit", writes!("4.5.6", "VERSION")),
                ],
            ),
        ],
    },
    Bump {
        language: "rust",
        file: "Cargo.toml",
        content: "[package]\nname = \"demo\"\nversion = \"1.2.3\"\n",
        tools: &[
            ("rustc", &[]),
            (
                "cargo",
                &[
                    ("set-version --version", "true"),
                    ("set-version --bump patch", writes!("1.2.4", "Cargo.toml")),
                    ("set-version --bump minor", writes!("1.3.0", "Cargo.toml")),
                    ("set-version --bump major", writes!("2.0.0", "Cargo.toml")),
                    ("set-version 4.5.6", writes!("4.5.6", "Cargo.toml")),
                    ("generate-lockfile", "true"),
                ],
            ),
        ],
    },
    Bump {
        language: "swift",
        file: "project.txt",
        content: "1.2.3\n",
        tools: &[(
            "agvtool",
            &[
                ("what-marketing-version", "true"),
                ("what-marketing-version -terse1", "cat project.txt"),
                (
                    "new-marketing-version 1.2.4",
                    writes!("1.2.4", "project.txt"),
                ),
                (
                    "new-marketing-version 1.3.0",
                    writes!("1.3.0", "project.txt"),
                ),
                (
                    "new-marketing-version 2.0.0",
                    writes!("2.0.0", "project.txt"),
                ),
                (
                    "new-marketing-version 4.5.6",
                    writes!("4.5.6", "project.txt"),
                ),
            ],
        )],
    },
];

fn bump_project(bump: &Bump, content: &str, version: &str) -> TemplateProject {
    TemplateProject::new(
        BOTH_MODES[0],
        &format!("{}/version-bump", bump.language),
        &format!("inputs: {{bump: \"{version}\"}}"),
        &[(bump.file, content)],
        bump.tools,
    )
}

#[test]
fn version_bump_templates_write_the_expected_version() {
    for bump in &BUMPS {
        for (version, expected) in RESULTS {
            for shell in shells() {
                println!("{} {} {version} {shell}", bump.language, bump.file);
                let project = bump_project(bump, bump.content, version);

                let (exit_code, printed) = project.run_as_text(shell);

                assert_eq!(exit_code, Some(0), "{printed}");
                let written = project.project.read(bump.file);
                assert_eq!(written, bump.content.replace("1.2.3", expected));
                let left_over = fs::read_dir(&project.project.root).unwrap();
                let names =
                    left_over.map(|entry| entry.unwrap().file_name().into_string().unwrap());
                assert!(names.into_iter().all(|name| !name.contains("bivvy-new")));
            }
        }
    }
}

#[test]
fn version_bump_templates_bump_again_on_every_run() {
    for bump in BUMPS.iter().take(6) {
        for case in BOTH_MODES {
            println!("{} {case:?}", bump.language);
            let project = TemplateProject::new(
                case,
                &format!("{}/version-bump", bump.language),
                "inputs: {bump: patch}",
                &[(bump.file, bump.content)],
                bump.tools,
            );
            assert_ran(&project.run(), STEP, case);
            assert_ran(&project.run(), STEP, case);
            let expected = bump.content.replace("1.2.3", "1.2.5");
            assert_eq!(project.project.read(bump.file), expected);
        }
    }
}

#[test]
fn version_bump_templates_change_nothing_when_the_version_is_unclear() {
    for bump in BUMPS.iter().take(7) {
        let twice = format!("{0}{0}", bump.content);
        let mut unclear = vec![
            (bump.content.replace("1.2.3", "1.2.x"), "patch"),
            (bump.content.replace("1.2.3", ""), "minor"),
            (bump.content.replace("1.2.3", "1.2.3-SNAPSHOT"), "major"),
            (bump.content.to_string(), "latest"),
        ];
        if bump.language != "java" {
            unclear.push((twice, "patch"));
        }
        for (content, version) in &unclear {
            for shell in shells() {
                println!("{} {version} {shell}: {content}", bump.language);
                let project = bump_project(bump, content, version);

                let (exit_code, printed) = project.run_as_text(shell);

                assert_eq!(exit_code, Some(1), "{printed}");
                assert!(printed.contains("Nothing was changed."), "{printed}");
                assert_eq!(&project.project.read(bump.file), content);
            }
        }
    }
}

#[test]
fn dotnet_bump_adds_a_missing_version_only_when_it_is_given() {
    let bump = &BUMPS[0];
    for shell in shells() {
        let project = bump_project(bump, CSPROJ_WITHOUT_VERSION, "4.5.6");
        assert_eq!(project.run_as_text(shell).0, Some(0));
        let expected = CSPROJ_WITHOUT_VERSION.replacen(
            "  </PropertyGroup>",
            "    <Version>4.5.6</Version>\n  </PropertyGroup>",
            1,
        );
        assert_eq!(project.project.read(bump.file), expected);

        let project = bump_project(bump, CSPROJ_WITHOUT_VERSION, "patch");
        assert_eq!(project.run_as_text(shell).0, Some(1));
        assert_eq!(project.project.read(bump.file), CSPROJ_WITHOUT_VERSION);
    }
}

#[test]
fn go_bump_prints_the_version_after_the_latest_release_tag() {
    let tags: [(&[&str], &str, Option<&str>); 6] = [
        (
            &["v1.2.3", "v1.1.9", "v1.3.0-rc.1"],
            "patch",
            Some("v1.2.4"),
        ),
        (&["v1.2.3"], "minor", Some("v1.3.0")),
        (&["v1.2.3"], "major", Some("v2.0.0")),
        (&["v1.2.3"], "4.5.6", Some("v4.5.6")),
        (&[], "patch", Some("v0.0.1")),
        (&["vnext"], "patch", None),
    ];
    for (existing, version, expected) in tags {
        for shell in shells() {
            println!("{existing:?} {version} {shell}");
            let project = TemplateProject::new(
                BOTH_MODES[0],
                "go/version-bump",
                &format!("inputs: {{bump: \"{version}\"}}"),
                &[("go.mod", "module demo\n")],
                &[("go", &[])],
            );
            for tag in existing {
                project.project.git(&["tag", tag]);
            }

            let (exit_code, printed) = project.run_as_text(shell);

            match expected {
                Some(expected) => {
                    assert_eq!(exit_code, Some(0), "{printed}");
                    assert!(
                        printed.lines().any(|line| line.trim() == expected),
                        "{printed}"
                    );
                }
                None => assert_eq!(exit_code, Some(1), "{printed}"),
            }
        }
    }
}
